//! The `lumen_bind` host for Pascal Script (`"pascal"`): every `#[op]` / `#[module]` / `#[class]`
//! declared once is exposed to typed Pascal scripts.
//!
//! Functions become procedures of the environment, classes host classes with methods,
//! properties and constructors (`TName.Create`), enumerations and sets their Pascal types and
//! records Pascal records. `var` / `out` parameters are written back through `ret_vars`.

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::rc::Rc;

use lumen_bind::{
    flags, setter_property, BigInt, CallHost, Class, Data, EnumDesc, Field, FnDesc, FnItem, Host, Index, IntKind, IntoError,
    IntoRet, Kind, Methods, Mode, Module, ModuleItems, Native, NativeError, NextRet, RecordDesc, RecordHost, Role, Slot,
};
use lumen_bind::signature;
use lumen_common::smuggle::{smuggle, smuggled};
use lumen_vm::heap::{Gc, Ref, RefMut};

use crate::env::{pascal_name, HostProc, Member, Property, Symbol};
use crate::obj::{alloc, HostData, HostObj, NativeEntry, NativeFn, Obj, ObjKind, SetBits};
use crate::ops;
use crate::runtime::Runtime;
use crate::system::lists::fns::Object;
use crate::types::{Type, TypeRef};
use crate::value::Value;

const OUT_OF_RANGE: u8 = 10;
const TYPE_MISMATCH: u8 = 12;
const DIVIDE_BY_ZERO: u8 = 15;
const EXCEPTION: u8 = 20;
const NULL_POINTER: u8 = 21;
const CUSTOM_ERROR: u8 = 24;

/// The Pascal Script host.
pub struct Pas;

/// Makes the data of a host object from a boxed value of one class; `None` for another type.
pub(crate) type HostBox = fn(Box<dyn Any>) -> Option<Box<dyn HostData>>;

fn host_box<T: Class>(value: Box<dyn Any>) -> Option<Box<dyn HostData>> {
    value.downcast::<T>().ok().map(|value| value as Box<dyn HostData>)
}

trait Guard {}
impl<T> Guard for T {}

pub struct Cx<'s> {
    rt: *mut Runtime,
    /// The arguments as natives read them: `var` arguments by their current value.
    args: &'s [Value],
    /// The arguments as the script passed them (cells and references for `var` / `out`).
    orig: &'s [Value],
    this: &'s Value,
    desc: &'static FnDesc,
    guards: RefCell<Vec<Box<dyn Guard>>>,
    keep: RefCell<Vec<Box<dyn Any>>>,
}

struct SyncValue(Value);
// SAFETY: `Nil` holds no handle.
unsafe impl Sync for SyncValue {}
static ABSENT: SyncValue = SyncValue(Value::Nil);

fn fn_name(desc: &FnDesc) -> String {
    let base = desc.fixed_name(Pas::NAME).map(str::to_string).unwrap_or_else(|| pascal_name(desc.name));
    match desc.class() {
        Some(c) => format!("{}.{}", c.name_for(Pas::NAME), base),
        None => base,
    }
}

impl<'s> Cx<'s> {
    pub fn type_error(&self, at: Slot, expected: &str) -> Value {
        let who = match at.index() {
            None => "Object".to_string(),
            Some(i) => format!("Argument {}", i + 1),
        };
        let elem = at.element().map(|k| format!(", element {}", k + 1)).unwrap_or_default();
        ops::throw(TYPE_MISMATCH, &format!("{who} of {}{elem}: {expected} expected", fn_name(self.desc)))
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

fn is_ref(v: &Value) -> bool {
    matches!(v, Value::Cell(_) | Value::Ref(_)) || ops::pair_ref(v).is_some()
}

fn call<N: Native<Pas>>(rt: &mut Runtime, args: &[Value]) -> Result<Value, Value> {
    let desc = N::DESC;
    let (this, args) = if desc.role.has_receiver() {
        (args.first().unwrap_or(&ABSENT.0), args.get(1..).unwrap_or(&[]))
    } else {
        (&ABSENT.0, args)
    };
    let mut mapped = Vec::new();
    let used: &[Value] = if desc.named().any(|p| !matches!(p.mode, Mode::Value)) {
        mapped.reserve(args.len());
        for (i, a) in args.iter().enumerate() {
            let v = match desc.named().nth(i).map(|p| p.mode) {
                Some(Mode::Out) => Value::Nil,
                Some(Mode::Var) if is_ref(a) => ops::read_ref(rt, a),
                _ => a.clone(),
            };
            mapped.push(v);
        }
        &mapped
    } else {
        args
    };
    let cx = Cx { rt, args: used, orig: args, this, desc, guards: RefCell::new(Vec::new()), keep: RefCell::new(Vec::new()) };
    N::call(&cx)
}

impl IntoRet<Pas> for Value {
    const MAY_RUN: bool = false;
    fn into_ret(self, _: &mut Runtime) -> Result<Value, Value> {
        Ok(self)
    }
}

impl IntoRet<Pas> for crate::value::PStr {
    const MAY_RUN: bool = false;
    fn into_ret(self, _: &mut Runtime) -> Result<Value, Value> {
        Ok(Value::Str(self))
    }
}

impl lumen_bind::Elem for Value {}
impl lumen_bind::Typed for Value {
    const TY: lumen_bind::Ty = lumen_bind::Ty::Any;
}

impl IntoError<Pas> for Value {
    fn into_error(self, _: &mut Runtime) -> Value {
        self
    }
}

impl<'a> lumen_bind::FromArg<'a, Pas> for &'a Value {
    #[inline]
    fn from_arg(_: &'a Cx<'_>, v: &'a Value, _: Slot) -> Result<Self, Value> {
        Ok(v)
    }
}

impl<'a> lumen_bind::FromArg<'a, Pas> for Value {
    #[inline]
    fn from_arg(_: &'a Cx<'_>, v: &'a Value, _: Slot) -> Result<Self, Value> {
        Ok(v.clone())
    }
}

fn host_instance<T: Class>(cx: &Cx<'_>, v: &Value, at: Slot, mutable: bool) -> Result<*mut T, Value> {
    let name = T::DESC.name_for(Pas::NAME);
    let g = match v {
        Value::Host(g) => g,
        Value::Nil => return Err(ops::throw(NULL_POINTER, "")),
        _ => return Err(cx.type_error(at, name)),
    };
    let g: &Gc<Obj> = cx.keep(Box::new(g.clone()));
    let in_use = || ops::throw(EXCEPTION, "object is already in use");
    if mutable {
        let mut r: RefMut<'_, Obj> = g.try_borrow_mut().map_err(|_| in_use())?;
        let ObjKind::Host(h) = &mut r.kind else { return Err(cx.type_error(at, name)) };
        let p: *mut T = lumen_bind::class_view_mut::<T>(h.data.any_mut()).ok_or_else(|| cx.type_error(at, name))?;
        cx.guard(r);
        Ok(p)
    } else {
        let r: Ref<'_, Obj> = g.try_borrow().map_err(|_| in_use())?;
        let ObjKind::Host(h) = &r.kind else { return Err(cx.type_error(at, name)) };
        // Every class extends `TObject`, also one whose Rust type does not say so.
        let root = || lumen_bind::class_view::<T>(&Object);
        let p = lumen_bind::class_view::<T>(h.data.any()).or_else(root).ok_or_else(|| cx.type_error(at, name))? as *const T as *mut T;
        cx.guard(r);
        Ok(p)
    }
}

fn wrap_int(n: i64, kind: IntKind) -> i128 {
    match (kind.bits >= 64, kind.signed) {
        (true, true) => n as i128,
        (true, false) => n as u64 as i128,
        (false, true) => {
            let s = 64 - kind.bits as u32;
            ((n << s) >> s) as i128
        }
        (false, false) => (n as u64 & ((1u64 << kind.bits) - 1)) as i128,
    }
}

fn plain_int(v: &Value) -> Option<i64> {
    match v {
        Value::Int(i) => Some(*i),
        Value::Float(f) => Some(*f as i64),
        Value::Bool(b) => Some(*b as i64),
        Value::Char(c) => Some(*c as i64),
        _ => None,
    }
}

impl lumen_bind::FilesHost for Pas {
    type Files = lumen_os::access::Files;
    fn files(cx: &Cx<'_>) -> Self::Files {
        <Pas as Host>::with_ctx(cx, |rt| rt.access.files().clone())
    }
}

impl Host for Pas {
    const NAME: &'static str = "pascal";
    type Tag = lumen_bind::hosts::Pascal;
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

    fn bind<'c, const N: usize>(cx: &'c Cx<'_>) -> Result<[Option<&'c Value>; N], Value> {
        let mut out = [None; N];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = cx.args.get(i);
        }
        Ok(out)
    }
    fn rest<'c>(cx: &'c Cx<'_>) -> &'c [Value] {
        cx.args.get(cx.desc.named().count()..).unwrap_or(&[])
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
    fn ret<T: IntoRet<Self>>(cx: &Cx<'_>, r: T) -> Result<Value, Value> {
        Self::with_ctx(cx, |rt| r.into_ret(rt))
    }
    fn ret_vars<const N: usize>(cx: &Cx<'_>, ret: Option<Value>, vars: [(u32, Value); N]) -> Result<Value, Value> {
        for (i, v) in vars {
            if let Some(r) = cx.orig.get(i as usize).filter(|r| is_ref(r)) {
                Self::with_ctx(cx, |rt| ops::write_ref(rt, r, v))?;
            }
        }
        Ok(ret.unwrap_or(Value::Nil))
    }
    fn ret_next<T: NextRet<Self>>(cx: &Cx<'_>, r: T) -> Result<Value, Value> {
        Self::with_ctx(cx, |rt| r.into_next(rt))
    }
    fn construct<T: Class>(cx: &Cx<'_>, value: T) -> Result<Value, Value> {
        Self::with_ctx(cx, |rt| Self::new_instance(rt, value))
    }

    fn is_none(v: &Value) -> bool {
        matches!(v, Value::Nil | Value::Null)
    }
    fn to_f64(cx: &Cx<'_>, v: &Value, at: Slot) -> Result<f64, Value> {
        match v {
            Value::Int(i) => Ok(*i as f64),
            Value::Float(f) => Ok(*f),
            Value::Bool(b) => Ok(*b as i64 as f64),
            _ => Err(cx.type_error(at, "Double")),
        }
    }
    fn to_int(cx: &Cx<'_>, v: &Value, at: Slot, kind: IntKind) -> Result<i128, Value> {
        match plain_int(v) {
            Some(n) => Ok(wrap_int(n, kind)),
            None => Err(cx.type_error(at, "Integer")),
        }
    }
    fn to_index(cx: &Cx<'_>, v: &Value, at: Slot) -> Result<Index, Value> {
        let n = Self::to_int(cx, v, at, IntKind::new(64, true, false))? as i64;
        Ok(if n <= 0 { Index::BEFORE_START } else { Index(n - 1) })
    }
    fn from_index(_: &mut Runtime, i: Index) -> Result<Value, Value> {
        Ok(Value::Int(if i.0 == i64::MIN { 0 } else { i.0 + 1 }))
    }
    fn to_bigint(cx: &Cx<'_>, v: &Value, at: Slot) -> Result<BigInt, Value> {
        Self::to_int(cx, v, at, IntKind::new(64, true, false)).map(BigInt::from_i128)
    }
    fn to_bool(cx: &Cx<'_>, v: &Value, at: Slot) -> Result<bool, Value> {
        match v {
            Value::Bool(b) => Ok(*b),
            Value::Int(i) => Ok(*i != 0),
            _ => Err(cx.type_error(at, "Boolean")),
        }
    }
    fn is_true(v: &Value) -> bool {
        matches!(v, Value::Bool(true))
    }
    fn to_char(cx: &Cx<'_>, v: &Value, at: Slot) -> Result<char, Value> {
        match v {
            Value::Char(c) => Ok(char::from_u32(*c as u32).unwrap_or_else(|| smuggle(*c))),
            Value::Str(s) => {
                let units = lumen_common::smuggle::utf16_units(s.as_str());
                match units[..] {
                    [c] => Ok(char::from_u32(u32::from(c)).unwrap_or_else(|| smuggle(c))),
                    _ => Err(cx.type_error(at, "Char")),
                }
            }
            _ => Err(cx.type_error(at, "Char")),
        }
    }
    fn to_str<'c>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> Result<&'c str, Value> {
        match v {
            Value::Str(s) => Ok(s.as_str()),
            Value::Char(c) => Ok(cx.keep(Box::new(ops::chars_to_string(&[*c]))).as_str()),
            _ => Err(cx.type_error(at, "String")),
        }
    }
    fn to_bytes<'c>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> Result<&'c [u8], Value> {
        match v {
            Value::Str(s) => Ok(&cx.keep(Box::new(s.as_str().chars().map(|c| c as u32 as u8).collect::<Vec<u8>>()))[..]),
            _ => Err(cx.type_error(at, "String")),
        }
    }
    fn to_bytes_mut<'c>(cx: &'c Cx<'_>, _: &'c Value, at: Slot) -> Result<&'c mut [u8], Value> {
        Err(cx.type_error(at, "var parameter"))
    }
    fn to_byte_vec(cx: &Cx<'_>, v: &Value, at: Slot) -> Result<Vec<u8>, Value> {
        Self::to_bytes(cx, v, at).map(<[u8]>::to_vec)
    }
    fn to_seq<'c>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> Result<&'c [Value], Value> {
        match v {
            Value::Array(_) | Value::Nil => Ok(&cx.keep(Box::new(ops::items(v)))[..]),
            _ => Err(cx.type_error(at, "array")),
        }
    }
    fn class_ref<'c, T: Class>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> Result<&'c T, Value> {
        // SAFETY: the borrow guard is kept in `cx` for the call.
        host_instance::<T>(cx, v, at, false).map(|p| unsafe { &*p })
    }
    fn class_mut<'c, T: Class>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> Result<&'c mut T, Value> {
        // SAFETY: as `class_ref`, with an exclusive guard.
        host_instance::<T>(cx, v, at, true).map(|p| unsafe { &mut *p })
    }
    fn to_enum(cx: &Cx<'_>, v: &Value, at: Slot, desc: &'static EnumDesc) -> Result<i128, Value> {
        match v {
            Value::Int(i) => Ok(*i as i128),
            _ => Err(cx.type_error(at, desc.name_for(Self::NAME))),
        }
    }
    fn to_set(cx: &Cx<'_>, v: &Value, at: Slot, desc: &'static EnumDesc) -> Result<[u64; 4], Value> {
        if let Value::Set(g) = v {
            if let ObjKind::Set(bits) = &g.borrow().kind {
                return Ok(bits.0);
            }
        }
        Err(cx.type_error(at, &format!("set of {}", desc.name_for(Self::NAME))))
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
    fn from_int(_: &mut Runtime, n: i128) -> Result<Value, Value> {
        Ok(Value::Int(n as i64))
    }
    fn from_bigint(_: &mut Runtime, n: BigInt) -> Result<Value, Value> {
        n.to_i64().map(Value::Int).ok_or_else(|| ops::throw(OUT_OF_RANGE, ""))
    }
    fn from_str(_: &mut Runtime, s: &str) -> Value {
        Value::str(s)
    }
    fn from_char(_: &mut Runtime, c: char) -> Value {
        Value::Char(smuggled(c).unwrap_or_else(|| c.encode_utf16(&mut [0; 2])[0]))
    }
    fn from_string(_: &mut Runtime, s: String) -> Value {
        Value::string(s)
    }
    fn from_bytes(_: &mut Runtime, b: Vec<u8>) -> Value {
        Value::string(b.into_iter().map(char::from).collect())
    }
    fn from_list(_: &mut Runtime, items: Vec<Value>) -> Value {
        ops::new_array(items)
    }
    fn from_tuple(_: &mut Runtime, items: Vec<Value>) -> Value {
        ops::new_array(items)
    }
    fn from_enum(_: &mut Runtime, n: u8, _: &'static EnumDesc) -> Result<Value, Value> {
        Ok(Value::Int(n as i64))
    }
    fn from_set(_: &mut Runtime, bits: [u64; 4], _: &'static EnumDesc) -> Result<Value, Value> {
        Ok(ops::new_set(SetBits(bits)))
    }
    fn new_instance<T: Class>(rt: &mut Runtime, value: T) -> Result<Value, Value> {
        let Some(class) = rt.host_classes.get(&TypeId::of::<T>()).copied() else {
            return Err(ops::throw(CUSTOM_ERROR, &format!("class {} is not registered", T::DESC.name_for(Self::NAME))));
        };
        Ok(Value::Host(alloc(ObjKind::Host(HostObj { class, data: Box::new(value) }))))
    }
    fn iter_step(_: &mut Runtime, item: Option<Value>) -> Result<Value, Value> {
        Ok(item.unwrap_or(Value::Nil))
    }
    fn error(_: &mut Runtime, e: NativeError) -> Value {
        use lumen_bind::ErrorKind;
        match e.kind {
            ErrorKind::ZeroDivision => ops::throw(DIVIDE_BY_ZERO, ""),
            ErrorKind::Index => ops::throw(OUT_OF_RANGE, ""),
            _ => ops::throw(CUSTOM_ERROR, e.message.as_ref()),
        }
    }

    fn class_object<T: Methods<Self>>(rt: &mut Runtime) -> Result<Value, Value> {
        if !T::DESC.exposed_to(Self::NAME) || rt.host_classes.contains_key(&TypeId::of::<T>()) {
            return Ok(Value::Nil);
        }
        lumen_bind::register_class::<T>();
        T::base_class(rt)?;
        let id = rt.env.class_id(T::DESC);
        rt.host_classes.insert(TypeId::of::<T>(), id);
        rt.host_boxes.insert(TypeId::of::<T>(), host_box::<T>);
        let mut members = Vec::new();
        T::members(&mut members);
        for m in members.iter().filter(|m| m.desc.exposed_to(Self::NAME)) {
            let desc = m.desc;
            let mut name = desc.fixed_name(Self::NAME).map(str::to_string);
            let prop = matches!(desc.role, Role::Getter | Role::Setter) || desc.has(flags::INDEX_GET) || desc.has(flags::INDEX_SET);
            let setter = desc.role == Role::Setter || desc.has(flags::INDEX_SET);
            if name.is_none() {
                name = Some(match desc.role {
                    Role::Constructor => "Create".to_string(),
                    _ if setter => pascal_name(setter_property(desc.name)),
                    _ => pascal_name(desc.name),
                });
            }
            let name = name.unwrap_or_default();
            if matches!(desc.role, Role::Proto(_)) {
                continue;
            }
            let proc = Rc::new(proc_of(rt, &name, m));
            let key = name.to_ascii_lowercase();
            let class = &mut rt.env.classes[id as usize];
            if prop {
                let entry = class.members.entry(key.clone()).or_insert_with(|| Member::Property(Property::default()));
                if !matches!(entry, Member::Property(_)) {
                    *entry = Member::Property(Property::default());
                }
                if let Member::Property(p) = entry {
                    if setter {
                        p.set = Some(proc);
                    } else {
                        p.get = Some(proc);
                    }
                }
                if desc.has(flags::INDEX_DEFAULT) {
                    class.default_property = Some(key);
                }
            } else if desc.role.has_receiver() {
                class.members.insert(key, Member::Method(proc));
            } else {
                class.members.insert(key, Member::Static(proc));
            }
        }
        let mut consts = Vec::new();
        T::constants(&mut consts);
        for c in consts {
            let v = (c.value)(rt)?;
            let ty = type_or_variant(rt, &(c.ty)());
            rt.env.classes[id as usize].members.insert(c.name.to_ascii_lowercase(), Member::Const(ty, v));
        }
        rt.env.classes[id as usize].complete = true;
        Ok(Value::Nil)
    }

    fn module_object<M: Module<Self>>(rt: &mut Runtime) -> Result<Value, Value> {
        install_items(rt, ModuleItems::<Self>::of::<M>())?;
        Ok(Value::Nil)
    }
}

fn type_or_variant(rt: &mut Runtime, ty: &lumen_bind::Ty) -> TypeRef {
    rt.env.type_of(ty).unwrap_or_else(|| Rc::new(Type::Variant))
}

fn proc_of(rt: &mut Runtime, name: &str, item: &FnItem<Pas>) -> HostProc {
    let desc = item.desc;
    let sig = rt.env.sig_of(desc);
    let func = Value::Func(alloc(ObjKind::Native(NativeFn { f: item.entry, name: Rc::from(name), desc, leaf: item.leaf })));
    HostProc { name: Rc::from(name), sig, varargs: desc.has_varargs(), func }
}

fn install_items(rt: &mut Runtime, items: ModuleItems<Pas>) -> Result<(), Value> {
    for t in &items.types {
        rt.env.type_of(t);
    }
    for c in items.classes.iter().filter(|c| c.desc.exposed_to(Pas::NAME)) {
        (c.object)(rt)?;
    }
    for f in items.functions.iter().filter(|f| f.desc.exposed_to(Pas::NAME) && !matches!(f.desc.role, Role::Proto(_))) {
        let name = f.desc.fixed_name(Pas::NAME).map(str::to_string).unwrap_or_else(|| pascal_name(f.desc.name));
        let proc = Rc::new(proc_of(rt, &name, f));
        rt.env.add_proc(proc);
    }
    for k in &items.constants {
        let v = (k.value)(rt)?;
        let ty = type_or_variant(rt, &(k.ty)());
        rt.env.add_const(k.name, ty, v);
    }
    if let Some(init) = items.init {
        init(rt, &Value::Nil)?;
    }
    Ok(())
}

/// Declare everything module `M` has: its types, classes, functions and constants. A `uses`
/// clause may name it as a unit.
pub fn install_module<M: Module<Pas>>(rt: &mut Runtime) -> Result<(), String> {
    rt.env.units.insert(M::DESC.name_for(Pas::NAME).to_ascii_lowercase());
    install_items(rt, ModuleItems::<Pas>::of::<M>()).map_err(|e| rt.error_text(&e))
}

/// What the functions [`declare_module`] declares are: each stands for a member of a native
/// module, which a compiled program loads from the runtime it links with when it starts.
static BOUND: FnDesc = FnDesc {
    name: "",
    explicit: None,
    renames: &[],
    only: &[],
    skip: &[],
    hints: &[],
    owner: lumen_bind::Owner::None,
    role: Role::Function,
    doc: None,
    params: &[],
    max_pos: 0,
    min_pos: 0,
    flags: 0,
    needs: lumen_bind::Caps::NONE,
    rust_signature: "",
    scalar: None,
    raw: None,
    ret: any_type,
    body: None,
};

fn any_type() -> lumen_bind::Ty {
    lumen_bind::Ty::Any
}

/// Between the module and the member in the name of a function [`declare_module`] declares.
const MEMBER: char = '\u{1f}';

fn unlinked(_: &mut Runtime, _: &[Value]) -> Result<Value, Value> {
    Err(ops::throw(EXCEPTION, "a function of a native module runs only in a program compiled with the module"))
}

/// Declare what the signatures of a native module say it has, for a program compiled to load it
/// from the runtime it links with: its records and enumerations, and its functions with their
/// signatures. A `uses` clause may name it as a unit.
pub fn declare_module(rt: &mut Runtime, module: &signature::Module) {
    let unit = module.name_for(Pas::NAME);
    rt.env.units.insert(unit.to_ascii_lowercase());
    for t in &module.types {
        rt.env.declared_type(t);
    }
    for f in module.functions.iter().filter(|f| f.exposed_to(Pas::NAME)) {
        let name = f.fixed_name(Pas::NAME).map(str::to_string).unwrap_or_else(|| pascal_name(&f.name));
        let sig = rt.env.declared_sig(f);
        let native = NativeFn { f: unlinked, name: Rc::from(format!("{unit}{MEMBER}{}", f.member(Pas::NAME))), desc: &BOUND, leaf: false };
        let func = Value::Func(alloc(ObjKind::Native(native)));
        rt.env.add_proc(Rc::new(HostProc { name: Rc::from(name.as_str()), sig, varargs: f.has_varargs(), func }));
    }
}

/// The native module and the member a function [`declare_module`] declared stands for.
pub(crate) fn bound_member(native: &NativeFn) -> Option<(&str, &str)> {
    if !std::ptr::eq(native.desc, &BOUND) {
        return None;
    }
    native.name.split_once(MEMBER)
}

impl RecordHost for Pas {
    fn kind(_: &Cx<'_>, v: &Value) -> Kind {
        match v {
            Value::Nil | Value::Null => Kind::None,
            Value::Bool(_) => Kind::Bool,
            Value::Int(_) | Value::Float(_) => Kind::Number,
            Value::Str(_) | Value::Char(_) => Kind::Str,
            Value::Array(_) => Kind::List,
            Value::Record(_) => Kind::Record,
            _ => Kind::Other,
        }
    }

    fn field(cx: &Cx<'_>, _: &Value, _: Field, at: Slot) -> Result<Option<Value>, Value> {
        Err(cx.type_error(at, "record"))
    }

    fn record(_: &mut Runtime, _: &[Field], values: &[Value]) -> Result<Value, Value> {
        Ok(ops::new_record(values.to_vec()))
    }

    fn field_at(cx: &Cx<'_>, v: &Value, desc: &'static RecordDesc, i: usize, at: Slot) -> Result<Option<Value>, Value> {
        match v {
            Value::Record(g) => match &g.borrow().kind {
                ObjKind::Record(fields) => Ok(fields.get(i).cloned()),
                _ => Err(cx.type_error(at, desc.name_for(Self::NAME))),
            },
            Value::Nil => Err(ops::throw(NULL_POINTER, "")),
            _ => Err(cx.type_error(at, desc.name_for(Self::NAME))),
        }
    }

    fn record_of(_: &mut Runtime, _: &'static RecordDesc, values: &[Value]) -> Result<Value, Value> {
        Ok(ops::new_record(values.to_vec()))
    }
}

impl CallHost for Pas {
    fn check_callable(cx: &Cx<'_>, v: &Value, at: Slot) -> Result<(), Value> {
        match v {
            Value::Func(_) => Ok(()),
            _ => Err(cx.type_error(at, "procedure")),
        }
    }

    fn call_value(rt: &mut Runtime, f: &Value, args: Vec<Value>) -> Result<Value, Value> {
        rt.call_fn(f, &args)
    }

    fn to_data(_: &mut Runtime, v: &Value) -> Result<Data, Value> {
        data_of(v)
    }

    fn number(_: &mut Runtime, v: &Value) -> Result<f64, Value> {
        match v {
            Value::Int(n) => Ok(*n as f64),
            Value::Float(x) => Ok(*x),
            _ => Err(ops::throw(TYPE_MISMATCH, "the function gives no number")),
        }
    }

    fn truth(_: &mut Runtime, v: &Value) -> Result<bool, Value> {
        match v {
            Value::Bool(b) => Ok(*b),
            _ => Err(ops::throw(TYPE_MISMATCH, "the function gives no boolean")),
        }
    }
}

fn data_of(v: &Value) -> Result<Data, Value> {
    Ok(match v {
        Value::Nil | Value::Null => Data::None,
        Value::Bool(b) => Data::Bool(*b),
        Value::Int(n) => Data::Int(*n),
        Value::Float(x) => Data::Float(*x),
        Value::Str(s) => Data::Str(s.as_str().to_string()),
        Value::Char(c) => Data::Str(ops::chars_to_string(&[*c])),
        Value::Array(_) => Data::List(ops::items(v).iter().map(data_of).collect::<Result<_, _>>()?),
        _ => return Err(ops::throw(TYPE_MISMATCH, "value cannot be passed to a native")),
    })
}

/// Whether `v` is an instance of the host class named `class_name` or of one extending it.
pub fn host_is(rt: &Runtime, v: &Value, class_name: &str) -> bool {
    let Value::Host(g) = v else { return false };
    let ObjKind::Host(h) = &g.borrow().kind else { return false };
    match rt.env.get(class_name) {
        Some(Symbol::Type(t)) => match &**t {
            Type::Class(id) => rt.env.extends(h.class, *id),
            _ => false,
        },
        _ => false,
    }
}

/// A new instance of host class `T`, for passing to script events.
pub fn new_host<T: Class>(rt: &mut Runtime, value: T) -> Result<Value, Value> {
    Pas::new_instance(rt, value)
}

/// `f` on the value of host class `T` that `v` holds; `None` for anything else or a value in use.
pub fn with_host<T: Class, R>(v: &Value, f: impl FnOnce(&T) -> R) -> Option<R> {
    let Value::Host(g) = v else { return None };
    let r = g.try_borrow().ok()?;
    let ObjKind::Host(h) = &r.kind else { return None };
    lumen_bind::class_view::<T>(h.data.any()).map(f)
}
