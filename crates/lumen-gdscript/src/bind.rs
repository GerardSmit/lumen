//! The `lumen_bind` host for GDScript (`"gdscript"`): every `#[op]` / `#[module]` / `#[class]`
//! declared once is exposed to GDScript.
//!
//! Mapping: parameters are positional; a missing optional argument takes its default. A
//! `#[class]` becomes a native class: `#[constructor]` runs for `ClassName(args)`, methods and
//! statics keep their (snake_case) Rust names, getters and setters are properties, and
//! protocols give the operators (`add`, `sub`, `mul`, `truediv`, `mod`, `neg`, `eq`, `lt`, `le`,
//! `getitem` / `setitem`, `str`, `hash`, `bool`, `iter`, `copy`). Host values are value types:
//! assigning a property of a shared one copies it first (`copy`). Errors read like Godot's.
//!
//! Language built-ins declared as modules whose name starts with an uppercase letter
//! (`String`, `Array`, ...) are method tables of a builtin type: their first parameter is the
//! receiver, and argument numbers in errors count from the parameter after it.

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use lumen_bind::{BigInt, Class, FnDesc, Host, Index, IntKind, IntoError, IntoRet, Methods, Module, ModuleItems, Native, NativeError, NextRet, Role, Slot};
use lumen_vm::heap::{Gc, Ref, RefMut};

use crate::class::{class_ref, ClassObj};
use crate::obj::{alloc, HostObj, NativeEntry, NativeFn, Obj, ObjKind};
use crate::ops::{self, err, Op, R};
use crate::runtime::Runtime;
use crate::value::{vt, Value};

/// The GDScript host.
pub struct Gd;

trait Guard {}
impl<T> Guard for T {}

pub struct Cx<'s> {
    rt: *mut Runtime,
    args: &'s [Value],
    this: &'s Value,
    desc: &'static FnDesc,
    /// Argument numbers in errors skip a receiver passed as the first argument.
    skip: u32,
    guards: RefCell<Vec<Box<dyn Guard>>>,
    keep: RefCell<Vec<Box<dyn Any>>>,
}

struct SyncValue(Value);
// SAFETY: `Nil` holds no handle.
unsafe impl Sync for SyncValue {}
static ABSENT: SyncValue = SyncValue(Value::Nil);

impl<'s> Cx<'s> {
    fn rt(&self) -> &Runtime {
        // SAFETY: the runtime outlives the call; mutable access only goes through `with_ctx`.
        unsafe { &*self.rt }
    }

    fn fname(&self) -> &'static str {
        self.desc.fixed_name(Gd::NAME).unwrap_or(self.desc.name)
    }

    fn argn(&self, at: Slot) -> u32 {
        match at.index() {
            None => 0,
            Some(i) => i + 1 - self.skip,
        }
    }

    /// Godot's message for an argument that does not convert.
    pub fn type_error(&self, v: &Value, at: Slot, expected: &str) -> Value {
        let _ = self.rt();
        let base = match self.desc.module() {
            Some(m) if m.starts_with(char::is_uppercase) => m.to_string(),
            Some(_) | None => match self.desc.class() {
                Some(c) => c.name_for(Gd::NAME).to_string(),
                None => "@GlobalScope".to_string(),
            },
        };
        err(format!(
            "Invalid type in function '{}' in base '{}'. Cannot convert argument {} from {} to {}.",
            self.fname(),
            base,
            self.argn(at),
            v.variant_name(),
            expected
        ))
    }

    fn guard<G: Guard>(&self, g: G) {
        // SAFETY: the guard borrows an object boxed in `keep`, which outlives `guards`.
        let g: Box<dyn Guard + '_> = Box::new(g);
        let g = unsafe { std::mem::transmute::<Box<dyn Guard + '_>, Box<dyn Guard>>(g) };
        self.guards.borrow_mut().push(g);
    }

    fn keep<T: Any>(&self, b: Box<T>) -> &'s T {
        let p: *const T = &*b;
        self.keep.borrow_mut().push(b);
        // SAFETY: the box is owned by `keep` until the context drops, after the call.
        unsafe { &*p }
    }
}

fn call<N: Native<Gd>>(rt: &mut Runtime, args: &[Value]) -> R<Value> {
    let recv = N::DESC.role.has_receiver();
    let (this, args) = if recv { (args.first().unwrap_or(&ABSENT.0), args.get(1..).unwrap_or(&[])) } else { (&ABSENT.0, args) };
    let skip = match N::DESC.module() {
        Some(m) if m.starts_with(char::is_uppercase) => 1,
        _ => 0,
    };
    let cx = Cx { rt, args, this, desc: N::DESC, skip, guards: RefCell::new(Vec::new()), keep: RefCell::new(Vec::new()) };
    let n = cx.desc.named().count();
    let min = cx.desc.named().filter(|p| !p.optional()).count();
    if args.len() < min || (args.len() > n && !cx.desc.has_varargs()) {
        let base = match N::DESC.module() {
            Some(m) if m.starts_with(char::is_uppercase) => m.to_string(),
            _ => "@GlobalScope".into(),
        };
        let (got, want) = (args.len() as i64 - skip as i64, if args.len() < min { min } else { n } as i64 - skip as i64);
        let _ = got;
        return Err(err(format!(
            "Invalid call to function '{}' in base '{}'. Expected {} argument{}.",
            cx.fname(),
            base,
            want,
            if want == 1 { "" } else { "s" }
        )));
    }
    N::call(&cx)
}

impl IntoRet<Gd> for Value {
    const MAY_RUN: bool = false;
    fn into_ret(self, _: &mut Runtime) -> R<Value> {
        Ok(self)
    }
}

impl IntoRet<Gd> for lumen_vm::string::Utf8Str {
    const MAY_RUN: bool = false;
    fn into_ret(self, _: &mut Runtime) -> R<Value> {
        Ok(Value::Str(self))
    }
}

impl lumen_bind::Elem for Value {}

impl IntoError<Gd> for Value {
    fn into_error(self, _: &mut Runtime) -> Value {
        self
    }
}

impl<'a> lumen_bind::FromArg<'a, Gd> for &'a Value {
    #[inline]
    fn from_arg(_: &'a Cx<'_>, v: &'a Value, _: Slot) -> R<Self> {
        Ok(v)
    }
}

impl<'a> lumen_bind::FromArg<'a, Gd> for Value {
    #[inline]
    fn from_arg(_: &'a Cx<'_>, v: &'a Value, _: Slot) -> R<Self> {
        Ok(v.clone())
    }
}

/// The receiver or an argument that must be an array.
pub struct ArrayArg(pub Gc<Obj>);

impl<'a> lumen_bind::FromArg<'a, Gd> for ArrayArg {
    fn from_arg(cx: &'a Cx<'_>, v: &'a Value, at: Slot) -> R<Self> {
        match v {
            Value::Array(g) => Ok(ArrayArg(g.clone())),
            _ => Err(cx.type_error(v, at, "Array")),
        }
    }
}

/// An argument that must be a dictionary.
pub struct DictArg(pub Gc<Obj>);

impl<'a> lumen_bind::FromArg<'a, Gd> for DictArg {
    fn from_arg(cx: &'a Cx<'_>, v: &'a Value, at: Slot) -> R<Self> {
        match v {
            Value::Dict(g) => Ok(DictArg(g.clone())),
            _ => Err(cx.type_error(v, at, "Dictionary")),
        }
    }
}

/// An argument that must be a packed array.
pub struct PackedArg(pub Gc<Obj>);

impl<'a> lumen_bind::FromArg<'a, Gd> for PackedArg {
    fn from_arg(cx: &'a Cx<'_>, v: &'a Value, at: Slot) -> R<Self> {
        match v {
            Value::Packed(g) => Ok(PackedArg(g.clone())),
            _ => Err(cx.type_error(v, at, "PackedArray")),
        }
    }
}

/// An argument that must be callable.
pub struct CallableArg(pub Value);

impl<'a> lumen_bind::FromArg<'a, Gd> for CallableArg {
    fn from_arg(cx: &'a Cx<'_>, v: &'a Value, at: Slot) -> R<Self> {
        match v {
            Value::Callable(_) => Ok(CallableArg(v.clone())),
            _ => Err(cx.type_error(v, at, "Callable")),
        }
    }
}

fn host_instance<T: Class>(cx: &Cx<'_>, v: &Value, at: Slot, mutable: bool) -> R<*mut T> {
    let name = T::DESC.name_for(Gd::NAME);
    let Value::Host(g) = v else { return Err(cx.type_error(v, at, name)) };
    let g = cx.keep(Box::new(g.clone()));
    if mutable {
        let mut r: RefMut<'_, Obj> = g.try_borrow_mut().map_err(|_| err("object is already in use"))?;
        let ObjKind::Host(h) = &mut r.kind else { return Err(cx.type_error(v, at, name)) };
        let p: *mut T = lumen_bind::class_view_mut::<T>(&mut *h.data).ok_or_else(|| cx.type_error(v, at, name))?;
        cx.guard(r);
        Ok(p)
    } else {
        let r: Ref<'_, Obj> = g.try_borrow().map_err(|_| err("object is already in use"))?;
        let ObjKind::Host(h) = &r.kind else { return Err(cx.type_error(v, at, name)) };
        let p = lumen_bind::class_view::<T>(&*h.data).ok_or_else(|| cx.type_error(v, at, name))? as *const T as *mut T;
        cx.guard(r);
        Ok(p)
    }
}

impl lumen_bind::FilesHost for Gd {
    type Files = lumen_os::access::Files;
    fn files(cx: &Cx<'_>) -> Self::Files {
        <Gd as Host>::with_ctx(cx, |rt| rt.access.files().clone())
    }
}

impl Host for Gd {
    const NAME: &'static str = "gdscript";
    type Tag = lumen_bind::hosts::Other;
    type Value = Value;
    type Error = Value;
    type Ctx = Runtime;
    type Cx<'s> = Cx<'s>;
    type Entry = NativeEntry;

    fn entry<N: Native<Self>>() -> NativeEntry {
        call::<N>
    }

    fn granted(rt: &mut Runtime) -> lumen_bind::Caps {
        rt.access.caps()
    }

    fn bind<'c, const N: usize>(cx: &'c Cx<'_>) -> R<[Option<&'c Value>; N]> {
        let mut out = [None; N];
        for (i, _) in cx.desc.named().enumerate().take(N) {
            out[i] = cx.args.get(i);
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
    fn with_ctx<R2>(cx: &Cx<'_>, f: impl FnOnce(&mut Runtime) -> R2) -> R2 {
        // SAFETY: the runtime outlives the call and no other reference to it is live.
        f(unsafe { &mut *cx.rt })
    }
    fn ret<T: IntoRet<Self>>(cx: &Cx<'_>, r: T) -> R<Value> {
        Self::with_ctx(cx, |rt| r.into_ret(rt))
    }
    fn ret_next<T: NextRet<Self>>(cx: &Cx<'_>, r: T) -> R<Value> {
        Self::with_ctx(cx, |rt| r.into_next(rt))
    }
    fn construct<T: Class>(cx: &Cx<'_>, value: T) -> R<Value> {
        Self::with_ctx(cx, |rt| Self::new_instance(rt, value))
    }

    fn is_none(v: &Value) -> bool {
        v.is_nil()
    }
    fn to_f64(cx: &Cx<'_>, v: &Value, at: Slot) -> R<f64> {
        match v {
            Value::Int(i) => Ok(*i as f64),
            Value::Float(f) => Ok(*f),
            Value::Bool(b) => Ok(*b as i64 as f64),
            _ => Err(cx.type_error(v, at, "float")),
        }
    }
    fn to_int(cx: &Cx<'_>, v: &Value, at: Slot, kind: IntKind) -> R<i128> {
        let n: i128 = match v {
            Value::Int(i) => *i as i128,
            Value::Float(f) => *f as i64 as i128,
            Value::Bool(b) => *b as i128,
            _ => return Err(cx.type_error(v, at, "int")),
        };
        Ok(n.clamp(kind.min(), kind.max()))
    }
    fn to_index(cx: &Cx<'_>, v: &Value, at: Slot) -> R<Index> {
        Self::to_int(cx, v, at, IntKind::new(64, true, false)).map(|n| Index(n as i64))
    }
    fn to_bigint(cx: &Cx<'_>, v: &Value, at: Slot) -> R<BigInt> {
        Self::to_int(cx, v, at, IntKind::new(64, true, false)).map(BigInt::from_i128)
    }
    fn to_bool(cx: &Cx<'_>, v: &Value, at: Slot) -> R<bool> {
        match v {
            Value::Bool(b) => Ok(*b),
            Value::Int(i) => Ok(*i != 0),
            Value::Float(f) => Ok(*f != 0.0),
            _ => Err(cx.type_error(v, at, "bool")),
        }
    }
    fn is_true(v: &Value) -> bool {
        matches!(v, Value::Bool(true))
    }
    fn to_str<'c>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> R<&'c str> {
        match v.as_text() {
            Some(s) => Ok(s),
            None => Err(cx.type_error(v, at, "String")),
        }
    }
    fn to_bytes<'c>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> R<&'c [u8]> {
        match v {
            Value::Packed(g) => {
                let bytes = ops::with_packed(g, |p| match &p.data {
                    crate::obj::PackedData::Byte(b) => Some(b.clone()),
                    _ => None,
                });
                match bytes {
                    Some(b) => Ok(&cx.keep(Box::new(b))[..]),
                    None => Err(cx.type_error(v, at, "PackedByteArray")),
                }
            }
            _ => Err(cx.type_error(v, at, "PackedByteArray")),
        }
    }
    fn to_bytes_mut<'c>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> R<&'c mut [u8]> {
        Err(cx.type_error(v, at, "PackedByteArray"))
    }
    fn to_byte_vec(cx: &Cx<'_>, v: &Value, at: Slot) -> R<Vec<u8>> {
        Self::to_bytes(cx, v, at).map(<[u8]>::to_vec)
    }
    fn to_seq<'c>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> R<&'c [Value]> {
        match v {
            Value::Array(g) => Ok(&cx.keep(Box::new(ops::with_array(g, |a| a.items.clone())))[..]),
            Value::Packed(g) => Ok(&cx.keep(Box::new(ops::with_packed(g, |p| p.to_values())))[..]),
            _ => Err(cx.type_error(v, at, "Array")),
        }
    }
    fn class_ref<'c, T: Class>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> R<&'c T> {
        // SAFETY: the borrow guard is kept in `cx` for the call.
        host_instance::<T>(cx, v, at, false).map(|p| unsafe { &*p })
    }
    fn class_mut<'c, T: Class>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> R<&'c mut T> {
        // SAFETY: as `class_ref`, with an exclusive guard.
        host_instance::<T>(cx, v, at, true).map(|p| unsafe { &mut *p })
    }

    fn unit(_: &mut Runtime) -> Value {
        Value::Nil
    }
    fn none(_: &mut Runtime) -> Value {
        Value::Nil
    }
    fn from_bool(_: &mut Runtime, b: bool) -> Value {
        Value::Bool(b)
    }
    fn from_f64(_: &mut Runtime, x: f64) -> Value {
        Value::Float(x)
    }
    fn from_int(_: &mut Runtime, n: i128) -> R<Value> {
        Ok(Value::Int(n as i64))
    }
    fn from_bigint(_: &mut Runtime, n: BigInt) -> R<Value> {
        n.to_i64().map(Value::Int).ok_or_else(|| err("integer out of range"))
    }
    fn from_str(_: &mut Runtime, s: &str) -> Value {
        Value::str(s)
    }
    fn from_string(_: &mut Runtime, s: String) -> Value {
        Value::string(s)
    }
    fn from_bytes(_: &mut Runtime, b: Vec<u8>) -> Value {
        ops::new_packed(crate::obj::PackedObj { data: crate::obj::PackedData::Byte(b) })
    }
    fn from_list(_: &mut Runtime, items: Vec<Value>) -> Value {
        ops::new_array(items, None)
    }
    fn from_tuple(_: &mut Runtime, items: Vec<Value>) -> Value {
        ops::new_array(items, None)
    }
    fn new_instance<T: Class>(rt: &mut Runtime, value: T) -> R<Value> {
        let class = match rt.host_classes.get(&TypeId::of::<T>()) {
            Some(c) => c.clone(),
            None => return Err(err(format!("class {} is not registered", T::DESC.name))),
        };
        let type_id = vt::by_name(T::DESC.name_for(Gd::NAME)).unwrap_or(vt::OBJECT);
        Ok(Value::Host(alloc(ObjKind::Host(HostObj { type_id, class, data: Box::new(value) }))))
    }
    fn iter_step(_: &mut Runtime, item: Option<Value>) -> R<Value> {
        Ok(item.unwrap_or(Value::Nil))
    }
    fn error(_: &mut Runtime, e: NativeError) -> Value {
        err(e.message.to_string())
    }

    fn class_object<T: Methods<Self>>(rt: &mut Runtime) -> R<Value> {
        if let Some(c) = rt.host_classes.get(&TypeId::of::<T>()) {
            return Ok(Value::Class(c.clone()));
        }
        lumen_bind::register_class::<T>();
        let mut members = Vec::new();
        T::base_members(&mut members);
        members.retain(|m| m.desc.role != Role::Constructor);
        T::members(&mut members);
        let name = T::DESC.name_for(Gd::NAME);
        let type_id = vt::by_name(name).unwrap_or(vt::OBJECT);
        let mut hc = HostClass { name, type_id, ..HostClass::default() };
        for m in members.iter().filter(|m| m.desc.exposed_to(Gd::NAME)) {
            let mname = m.desc.fixed_name(Gd::NAME).unwrap_or(m.desc.name);
            let f = native_value(m, mname);
            match m.desc.role {
                Role::Constructor => hc.ctor = Some(f),
                Role::Getter => {
                    hc.getters.insert(mname, f);
                }
                Role::Setter => {
                    let prop = m.desc.fixed_name(Gd::NAME).unwrap_or_else(|| lumen_bind::setter_property(mname));
                    hc.setters.insert(prop, f);
                }
                Role::Static | Role::Function => {
                    hc.statics.insert(mname, f);
                }
                Role::Proto(p) => {
                    hc.protos.insert(p, f);
                }
                Role::Method => {
                    hc.methods.insert(mname, f);
                }
            }
        }
        let mut k = ClassObj::native(name, None);
        k.instantiable = true;
        for (n, f) in &hc.methods {
            k.natives.insert((*n).into(), f.clone());
        }
        let hc = Rc::new(hc);
        k.host = Some(hc.clone());
        let g = alloc(ObjKind::Class(k));
        rt.host_classes.insert(TypeId::of::<T>(), g.clone());
        rt.classes.insert(name.into(), g.clone());
        let mut consts = Vec::new();
        T::constants(&mut consts);
        for c in consts {
            let v = (c.value)(rt)?;
            if let ObjKind::Class(k) = &mut g.borrow_mut().kind {
                k.constants.insert(c.name.into(), v);
            }
        }
        if let Some(ctor) = hc.ctor.clone() {
            let id = type_id;
            if vt::NAMES.get(id as usize).is_some() && id != vt::OBJECT {
                HOST_CTORS.with(|m| m.borrow_mut().insert(id, ctor));
            }
        }
        rt.set_global(name, Value::Class(g.clone()));
        Ok(Value::Class(g))
    }

    fn module_object<M: Module<Self>>(rt: &mut Runtime) -> R<Value> {
        let items = ModuleItems::<Gd>::of::<M>();
        let d = ops::new_dict(None, None);
        let Value::Dict(dg) = &d else { unreachable!() };
        for f in items.functions.iter().filter(|f| f.desc.exposed_to(Self::NAME)) {
            let name = f.desc.fixed_name(Self::NAME).unwrap_or(f.desc.name);
            ops::dict_set(dg, Value::str(name), native_value(f, name));
        }
        for c in &items.classes {
            if c.desc.exposed_to(Self::NAME) {
                let v = (c.object)(rt)?;
                ops::dict_set(dg, Value::str(c.desc.name_for(Self::NAME)), v);
            }
        }
        for k in &items.constants {
            let v = (k.value)(rt)?;
            ops::dict_set(dg, Value::str(k.name), v);
        }
        if let Some(init) = items.init {
            init(rt, &d)?;
        }
        Ok(d)
    }
}

thread_local! {
    static HOST_CTORS: RefCell<HashMap<i64, Value>> = RefCell::new(HashMap::new());
}

/// The default value of a host type (`Vector2()`), constructed through its constructor.
pub fn host_default(id: i64) -> Option<Value> {
    let ctor = HOST_CTORS.with(|m| m.borrow().get(&id).cloned())?;
    with_rt(|rt| rt.call_fn(&ctor, &[]).ok()).flatten()
}

/// The components of a vector host value (its `x`, `y`, `z`, `w` properties).
pub fn host_components(v: &Value) -> Option<Vec<Value>> {
    let hc = host_class(v).filter(|_| matches!(v, Value::Host(_)))?;
    let mut out = Vec::new();
    for n in ["x", "y", "z", "w"] {
        let Some(f) = hc.getters.get(n).cloned() else { break };
        out.push(with_rt(|rt| rt.call_fn(&f, std::slice::from_ref(v)).ok()).flatten()?);
    }
    (!out.is_empty()).then_some(out)
}

/// The named properties of a host value, in order.
pub fn host_fields(v: &Value, names: &[&str]) -> Option<Vec<Value>> {
    let hc = host_class(v).filter(|_| matches!(v, Value::Host(_)))?;
    names
        .iter()
        .map(|n| {
            let f = hc.getters.get(*n).cloned()?;
            with_rt(|rt| rt.call_fn(&f, std::slice::from_ref(v)).ok()).flatten()
        })
        .collect()
}

/// The function object of `item`, which scripts call `name`.
fn native_value(item: &lumen_bind::FnItem<Gd>, name: &str) -> Value {
    let native = NativeFn { f: item.entry, name: name.into(), upvals: Vec::new(), arity: None, raw: item.desc.raw, leaf: item.leaf };
    Value::Func(alloc(ObjKind::Native(native)))
}

/// Install every function of module `M` as a global (utility functions).
pub fn install_globals<M: Module<Gd>>(rt: &mut Runtime) {
    let items = ModuleItems::<Gd>::of::<M>();
    for f in items.functions.iter().filter(|f| f.desc.exposed_to(Gd::NAME)) {
        let name = f.desc.fixed_name(Gd::NAME).unwrap_or(f.desc.name);
        rt.set_global(name, native_value(f, name));
    }
    for c in &items.classes {
        if c.desc.exposed_to(Gd::NAME) {
            let _ = (c.object)(rt);
        }
    }
}

/// Install module `M` as the global of its name, whose members scripts call as
/// `module.function(...)`.
pub fn install_module<M: Module<Gd>>(rt: &mut Runtime) -> R<()> {
    let object = Gd::module_object::<M>(rt)?;
    let module = lumen_bind::signature::Module::of::<Gd, M>();
    rt.set_global(module.name_for(Gd::NAME), object);
    rt.modules.push(Rc::new(module));
    Ok(())
}

/// Every function of module `M` by name (a builtin type's method table).
pub fn method_table<M: Module<Gd>>() -> HashMap<Rc<str>, Value> {
    let items = ModuleItems::<Gd>::of::<M>();
    let mut out = HashMap::new();
    for f in items.functions.iter().filter(|f| f.desc.exposed_to(Gd::NAME)) {
        let name = f.desc.fixed_name(Gd::NAME).unwrap_or(f.desc.name);
        out.insert(Rc::from(name), native_value(f, name));
    }
    out
}

/// Register the classes of module `M` (host value types) with the runtime.
pub fn install_classes<M: Module<Gd>>(rt: &mut Runtime) -> R<()> {
    let items = ModuleItems::<Gd>::of::<M>();
    for c in &items.classes {
        if c.desc.exposed_to(Gd::NAME) {
            (c.object)(rt)?;
        }
    }
    Ok(())
}

impl lumen_bind::CallHost for Gd {
    fn check_callable(cx: &Cx<'_>, v: &Value, at: Slot) -> R<()> {
        match v {
            Value::Callable(_) => Ok(()),
            _ => Err(cx.type_error(v, at, "Callable")),
        }
    }

    fn call_value(rt: &mut Runtime, f: &Value, args: Vec<Value>) -> R<Value> {
        rt.call_callable(f, &args)
    }

    fn to_data(_: &mut Runtime, v: &Value) -> R<lumen_bind::Data> {
        Ok(match v {
            Value::Nil => lumen_bind::Data::None,
            Value::Bool(b) => lumen_bind::Data::Bool(*b),
            Value::Int(n) => lumen_bind::Data::Int(*n),
            Value::Float(x) => lumen_bind::Data::Float(*x),
            _ => match v.as_text() {
                Some(s) => lumen_bind::Data::Str(s.to_owned()),
                None => return Err(err(format!("Cannot pass a value of type {} to a native.", v.variant_name()))),
            },
        })
    }

    fn number(_: &mut Runtime, v: &Value) -> R<f64> {
        match v {
            Value::Int(n) => Ok(*n as f64),
            Value::Float(x) => Ok(*x),
            Value::Bool(b) => Ok(f64::from(u8::from(*b))),
            _ => Err(err(format!("Cannot convert {} to float.", v.variant_name()))),
        }
    }

    fn truth(_: &mut Runtime, v: &Value) -> R<bool> {
        Ok(ops::truthy(v))
    }
}

// ---- host value classes -------------------------------------------------------------------------

#[derive(Default)]
pub struct HostClass {
    pub name: &'static str,
    pub type_id: i64,
    pub ctor: Option<Value>,
    pub methods: HashMap<&'static str, Value>,
    pub statics: HashMap<&'static str, Value>,
    pub getters: HashMap<&'static str, Value>,
    pub setters: HashMap<&'static str, Value>,
    pub protos: HashMap<&'static str, Value>,
}

fn host_class(v: &Value) -> Option<Rc<HostClass>> {
    match v {
        Value::Host(g) => match &g.borrow().kind {
            // SAFETY: classes are immutable once built.
            ObjKind::Host(h) => unsafe { class_ref(&h.class) }.host.clone(),
            _ => None,
        },
        Value::Class(g) => unsafe { class_ref(g) }.host.clone(),
        _ => None,
    }
}

fn host_class_of(g: &Gc<Obj>) -> Option<Rc<HostClass>> {
    match &g.borrow().kind {
        // SAFETY: as above.
        ObjKind::Host(h) => unsafe { class_ref(&h.class) }.host.clone(),
        _ => None,
    }
}

fn with_rt<T>(f: impl FnOnce(&mut Runtime) -> T) -> Option<T> {
    let p = CURRENT.with(|c| *c.borrow())?;
    // SAFETY: `CURRENT` is set while a runtime runs (see `enter`) and cleared after.
    Some(f(unsafe { &mut *p }))
}

thread_local! {
    static CURRENT: RefCell<Option<*mut Runtime>> = const { RefCell::new(None) };
}

/// Make `rt` the runtime host-value hooks that run without one (hashing, equality) use.
pub fn enter(rt: &mut Runtime) {
    CURRENT.with(|c| *c.borrow_mut() = Some(rt as *mut Runtime));
}

pub fn host_str(rt: &mut Runtime, g: &Gc<Obj>) -> String {
    let v = Value::Host(g.clone());
    let Some(hc) = host_class_of(g) else { return "<host>".into() };
    if let Some(f) = hc.protos.get("str").or_else(|| hc.protos.get("repr")).cloned() {
        if let Ok(r) = rt.call_fn(&f, &[v]) {
            return r.as_text().map(str::to_string).unwrap_or_default();
        }
    }
    format!("<{}>", hc.name)
}

pub fn host_eq(a: &Gc<Obj>, b: &Gc<Obj>) -> bool {
    let Some(hc) = host_class_of(a) else { return false };
    let Some(f) = hc.protos.get("eq").cloned() else { return Gc::ptr_eq(a, b) };
    with_rt(|rt| rt.call_fn(&f, &[Value::Host(a.clone()), Value::Host(b.clone())]).map(|r| ops::truthy(&r)).unwrap_or(false)).unwrap_or(false)
}

pub fn host_eq_defined(a: &Value, b: &Value) -> bool {
    matches!(a, Value::Host(_)) && matches!(b, Value::Host(_)) && host_class(a).zip(host_class(b)).is_some_and(|(x, y)| x.type_id == y.type_id)
}

pub fn host_hash(g: &Gc<Obj>) -> u64 {
    let Some(hc) = host_class_of(g) else { return 0 };
    if let Some(f) = hc.protos.get("hash").cloned() {
        if let Some(Ok(Value::Int(h))) = with_rt(|rt| rt.call_fn(&f, &[Value::Host(g.clone())])) {
            return h as u64;
        }
    }
    with_rt(|rt| {
        let s = host_str(rt, g);
        lumen_vm::string::Utf8Str::from(s).cached_hash() as u64
    })
    .unwrap_or(0)
}

pub fn host_is_zero(g: &Gc<Obj>) -> bool {
    let Some(hc) = host_class_of(g) else { return false };
    match hc.protos.get("bool").cloned() {
        Some(f) => with_rt(|rt| rt.call_fn(&f, &[Value::Host(g.clone())]).map(|r| !ops::truthy(&r)).unwrap_or(false)).unwrap_or(false),
        None => false,
    }
}

/// A copy of a host value (`copy` protocol), for copy-on-write.
pub fn host_clone(v: &Value) -> Value {
    let Some(hc) = host_class(v) else { return v.clone() };
    match hc.protos.get("copy").cloned() {
        Some(f) => with_rt(|rt| rt.call_fn(&f, std::slice::from_ref(v)).unwrap_or_else(|_| v.clone())).unwrap_or_else(|| v.clone()),
        None => v.clone(),
    }
}

/// A binary operator with a host value on either side.
pub fn host_binop(rt: &mut Runtime, op: Op, a: &Value, b: &Value) -> Option<R<Value>> {
    let (fwd, refl) = match op {
        Op::Add => ("add", "radd"),
        Op::Sub => ("sub", "rsub"),
        Op::Mul => ("mul", "rmul"),
        Op::Div => ("truediv", "rtruediv"),
        Op::Mod => ("mod", "rmod"),
        Op::Pow => ("pow", "rpow"),
        Op::Lt => ("lt", "gt"),
        Op::Le => ("le", "ge"),
        Op::Gt => ("gt", "lt"),
        Op::Ge => ("ge", "le"),
        Op::Eq | Op::Ne => ("eq", "eq"),
        _ => return None,
    };
    if let Some(hc) = host_class(a).filter(|_| matches!(a, Value::Host(_))) {
        if let Some(f) = hc.protos.get(fwd).cloned() {
            return Some(rt.call_fn(&f, &[a.clone(), b.clone()]).map_err(|e| operand_error(op, a, b, e)));
        }
    }
    if let Some(hc) = host_class(b).filter(|_| matches!(b, Value::Host(_))) {
        if let Some(f) = hc.protos.get(refl).cloned() {
            return Some(rt.call_fn(&f, &[b.clone(), a.clone()]).map_err(|e| operand_error(op, a, b, e)));
        }
    }
    None
}

fn operand_error(op: Op, a: &Value, b: &Value, e: Value) -> Value {
    match e.as_text() {
        Some(m) if m.contains("by zero") => e,
        _ => ops::invalid_operands(op, a, b),
    }
}

pub fn host_unop(a: &Value, name: &str) -> Option<R<Value>> {
    let hc = host_class(a)?;
    let f = hc.protos.get(name).cloned()?;
    with_rt(|rt| rt.call_fn(&f, std::slice::from_ref(a)))
}

/// A property of a host value (getter), or a method as a callable.
pub fn host_get(rt: &mut Runtime, v: &Value, name: &str) -> Option<R<Value>> {
    let hc = host_class(v)?;
    if let Some(f) = hc.getters.get(name).cloned() {
        return Some(rt.call_fn(&f, std::slice::from_ref(v)));
    }
    if let Some(f) = hc.methods.get(name).cloned() {
        return Some(Ok(ops::new_callable(crate::obj::CallableObj::Native { func: f, this: Some(v.clone()), name: name.into() })));
    }
    if let Some(f) = hc.protos.get("getitem").cloned() {
        return Some(rt.call_fn(&f, &[v.clone(), Value::str(name)]));
    }
    None
}

/// A property of a constant host value (`Vector2.ZERO.x`) at compile time.
pub fn host_get_const(rt: &mut Runtime, v: &Value, name: &str) -> Option<Value> {
    let f = host_class(v)?.getters.get(name).cloned()?;
    rt.call_fn_quiet(&f, std::slice::from_ref(v)).filter(ops::is_plain)
}

/// Set a property of a host value in place.
pub fn host_set(rt: &mut Runtime, v: &Value, name: &str, val: Value) -> Option<R<()>> {
    let hc = host_class(v)?;
    if let Some(f) = hc.setters.get(name).cloned() {
        return Some(rt.call_fn(&f, &[v.clone(), val]).map(|_| ()));
    }
    if let Some(f) = hc.protos.get("setitem").cloned() {
        return Some(rt.call_fn(&f, &[v.clone(), Value::str(name), val]).map(|_| ()));
    }
    None
}

pub fn host_index(rt: &mut Runtime, v: &Value, key: &Value) -> Option<R<Value>> {
    if let Some(n) = key.as_text() {
        return host_get(rt, v, n);
    }
    let hc = host_class(v)?;
    let f = hc.protos.get("getitem").cloned()?;
    Some(rt.call_fn(&f, &[v.clone(), key.clone()]))
}

pub fn host_set_index(rt: &mut Runtime, v: &Value, key: &Value, val: Value) -> Option<R<()>> {
    if let Some(n) = key.as_text() {
        return host_set(rt, v, n, val);
    }
    let hc = host_class(v)?;
    let f = hc.protos.get("setitem").cloned()?;
    Some(rt.call_fn(&f, &[v.clone(), key.clone(), val]).map(|_| ()))
}

pub fn host_iter(rt: &mut Runtime, v: &Value) -> Option<Vec<Value>> {
    let hc = host_class(v)?;
    let f = hc.protos.get("iter").cloned()?;
    let r = rt.call_fn(&f, std::slice::from_ref(v)).ok()?;
    ops::array_items(&r)
}

/// A host class's static method or method by name (for `Class.method` and method calls).
pub fn host_method(v: &Value, name: &str) -> Option<Value> {
    let hc = host_class(v)?;
    match v {
        Value::Class(_) => hc.statics.get(name).cloned(),
        _ => hc.methods.get(name).cloned(),
    }
}

/// Construct a host value through its class's constructor.
pub fn host_construct(rt: &mut Runtime, class: &Gc<Obj>, args: &[Value]) -> Option<R<Value>> {
    // SAFETY: as above.
    let hc = unsafe { class_ref(class) }.host.clone()?;
    let ctor = hc.ctor.clone()?;
    Some(rt.call_fn(&ctor, args).map_err(|e| {
        let msg = e.as_text().unwrap_or("").to_string();
        if msg.starts_with("Invalid call to function") || msg.starts_with("Invalid type") {
            err(format!("No constructor of \"{}\" matches the signature \"{}({})\".", hc.name, hc.name, args.iter().map(|a| a.variant_name()).collect::<Vec<_>>().join(", ")))
        } else {
            e
        }
    }))
}

/// `Variant::can_convert_strict` between a host type and another type.
pub fn host_can_convert(from: i64, to: i64) -> bool {
    let pair = |a: &str, b: &str| (vt::by_name(a), vt::by_name(b)) == (Some(from), Some(to)) || (vt::by_name(a), vt::by_name(b)) == (Some(to), Some(from));
    pair("Vector2", "Vector2i") || pair("Vector3", "Vector3i") || pair("Vector4", "Vector4i") || pair("Rect2", "Rect2i")
}

/// Convert a value to a host type by constructing it from the value.
pub fn host_convert(rt: &mut Runtime, v: &Value, to: i64) -> Option<R<Value>> {
    let ctor = HOST_CTORS.with(|m| m.borrow().get(&to).cloned())?;
    Some(rt.call_fn(&ctor, std::slice::from_ref(v)))
}
