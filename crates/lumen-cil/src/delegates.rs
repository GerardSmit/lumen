//! Delegates and function pointers (P1-5): `ldftn` / `ldvirtftn`, delegate construction and
//! invoke, multicast, events, closures over Roslyn display classes. Extension-op range:
//! `224..=239` (shared with `async_rt`).
//!
//! # Object model
//!
//! A delegate is an ordinary object of its delegate type whose instance fields are CoreLib's own
//! (.NET 11 unified every delegate into `Delegate`: `_helperObject`, `_target`, `_methodPtr`,
//! `_methodPtrAux`, `_extraData`), so the CoreLib code that reads them works on them unmodified.
//! The slot of each field is found by name over the base chain ([`Layout`]). `_methodPtr` and
//! `_methodPtrAux` hold function pointers ([`FnPtr`]): a `native int` that names a managed
//! method, a registered native, or one of three markers. CoreLib decides "closed" by
//! `_methodPtrAux == 0`, so the conventions are CoreCLR's:
//!
//! | delegate | `_target` | `_methodPtr` | `_methodPtrAux` | `_helperObject`, `_extraData` |
//! |---|---|---|---|---|
//! | closed over an object (instance method, or a static one closed over its first argument) | the object | the method | 0 | null, 0 |
//! | static or open instance | null | [`FnPtr::Shuffle`] | the method | null, 0 |
//! | multicast | null | [`FnPtr::Multicast`] | [`FnPtr::Invoke`] | the invocation list, its count |
//!
//! Invoke needs no native recursion: `callvirt D::Invoke` puts the delegate in the callee slot of
//! the call window, [`Lang::call_other`](lumen_vm::bytecode::Lang::call_other) rewrites the
//! window (prepending `_target` for the closed form) and retries, so a suspension (runtime async)
//! can cross a delegate call. A multicast delegate runs its list in a native loop; the result is
//! the last one's.
//!
//! CoreLib keeps the invocation list as a `Wrapper[]`, an array of `Delegate.Wrapper` structs
//! (one `Delegate Value` field, 8 bytes), and that is what the runtime builds, so the CoreLib code
//! that reads it (`GetInvocationList`, `GetHashCode`) runs unmodified. Its members that combine and
//! compare lists (`CombineImpl`, `RemoveImpl`, `Equals`, `HasSingleTarget`, `Target`, `TryGetAt`)
//! are replaced by natives ([`replacement`]).
//!//! # Function pointers
//!
//! `ldftn` pushes `native int` = [`FnPtr::encode`], `ldvirtftn` the same after virtual
//! resolution. `calli` (value types and pointers area) decodes with [`FnPtr::decode`] and calls
//! [`func_of`].

use std::collections::HashMap;
use std::rc::Rc;

use lumen_vm::bytecode::{CallOther, NativeCall};
use lumen_vm::heap::Gc;

use crate::heap::{alloc, payload, NativeEntry, Obj, ObjData, NO_TYPE};
use crate::objects::{load_elem, read_field, write_field};
use crate::types::Store;
use crate::runtime::{RtExc, Runtime, VmThread};
use crate::types::{MethodId, MethodImpl, TypeId, TypeKind};
use crate::value::Value;

type R<T> = Result<T, Value>;

const TAG_BITS: u32 = 3;
const TAG_METHOD: i64 = 1;
const TAG_SHUFFLE: i64 = 2;
const TAG_MULTICAST: i64 = 3;
const TAG_INVOKE: i64 = 4;
const TAG_NATIVE: i64 = 5;

/// A function pointer as `ldftn` pushes it and a delegate stores it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FnPtr {
    /// A managed method (or an internal call named by a `MethodDesc`).
    Method(MethodId),
    /// An index into [`State::natives`].
    Native(u32),
    /// `_methodPtr` of a delegate without a bound `this`: the method is in `_methodPtrAux`.
    Shuffle,
    /// `_methodPtr` of a multicast delegate.
    Multicast,
    /// `_methodPtrAux` of a multicast delegate (CoreLib's `GetInvokeMethod`).
    Invoke,
}

impl FnPtr {
    pub fn encode(self) -> i64 {
        let (tag, payload) = match self {
            FnPtr::Method(m) => (TAG_METHOD, m.0 as i64),
            FnPtr::Native(i) => (TAG_NATIVE, i as i64),
            FnPtr::Shuffle => (TAG_SHUFFLE, 0),
            FnPtr::Multicast => (TAG_MULTICAST, 0),
            FnPtr::Invoke => (TAG_INVOKE, 0),
        };
        payload << TAG_BITS | tag
    }

    /// `None` for null and for anything `encode` did not produce.
    pub fn decode(v: i64) -> Option<FnPtr> {
        let payload = v >> TAG_BITS;
        Some(match v & ((1 << TAG_BITS) - 1) {
            TAG_METHOD => FnPtr::Method(MethodId(payload as u32)),
            TAG_NATIVE => FnPtr::Native(payload as u32),
            TAG_SHUFFLE => FnPtr::Shuffle,
            TAG_MULTICAST => FnPtr::Multicast,
            TAG_INVOKE => FnPtr::Invoke,
            _ => return None,
        })
    }

    pub fn value(self) -> Value {
        Value::NInt(self.encode())
    }
}

/// Where each delegate field lives in an instance of one delegate type.
pub struct Layout {
    pub target: u32,
    pub method_ptr: u32,
    pub method_ptr_aux: u32,
    pub list: u32,
    pub count: u32,
}

#[derive(Default)]
pub struct State {
    layouts: HashMap<TypeId, Rc<Layout>>,
    /// Natives a function pointer can name ([`FnPtr::Native`]).
    pub natives: Vec<Value>,
    native_index: HashMap<usize, u32>,
    wrapper: Option<TypeId>,
    /// The native every [`op_delegate`] calls.
    op_trampoline: Option<FnPtr>,
}

/// The method of an [`op_delegate`]: its target is the `ObjData::Op` to run.
fn op_trampoline(rt: &mut Runtime, a: &[Value]) -> R<Value> {
    if let Some(Value::Obj(g)) = a.first() {
        // SAFETY: `a[0]` keeps the object alive; function objects never change kind.
        if let ObjData::Op(f) = unsafe { payload(g).data() } {
            let f = f.clone();
            return f(rt, &a[1..]);
        }
    }
    Err(rt.exc(RtExc::NullReference))
}

/// A delegate of type `ty` whose invocation runs `f` with the invoke arguments.
pub fn op_delegate(rt: &mut Runtime, ty: TypeId, f: Rc<crate::heap::OpFn>) -> R<Value> {
    let ptr = match rt.dl.op_trampoline {
        Some(p) => p,
        None => {
            let native = Value::Func(alloc(NO_TYPE, ObjData::Native(crate::heap::NativeFn { f: op_trampoline, name: "runtime delegate".into() })));
            let p = rt.native_fnptr(native);
            rt.dl.op_trampoline = Some(p);
            p
        }
    };
    let target = Value::Obj(alloc(NO_TYPE, ObjData::Op(f)));
    new_delegate(rt, ty, target, ptr.encode())
}

impl Runtime {
    /// The function pointer of a native function value (the same pointer for the same value).
    pub fn native_fnptr(&mut self, f: Value) -> FnPtr {
        let id = f.identity();
        if let Some(&i) = self.dl.native_index.get(&id) {
            return FnPtr::Native(i);
        }
        let i = self.dl.natives.len() as u32;
        self.dl.natives.push(f);
        self.dl.native_index.insert(id, i);
        FnPtr::Native(i)
    }

    /// An instance method of a value type: its `this` is a managed pointer, which a delegate over a
    /// boxed receiver takes into the box.
    pub(crate) fn on_value_type(&self, m: MethodId) -> bool {
        let md = self.ts.method(m);
        !md.is_static() && self.ts.is_value_type(md.owner)
    }

    pub fn is_delegate_type(&self, t: TypeId) -> bool {
        self.ts.ty(t).kind == TypeKind::Delegate
    }

    pub fn delegate_layout(&mut self, ty: TypeId) -> Result<Rc<Layout>, String> {
        if let Some(l) = self.dl.layouts.get(&ty) {
            return Ok(l.clone());
        }
        let named = self.ts.instance_field_auxes(ty)?;
        let slot = |n: &str| {
            named.get(n).copied().ok_or_else(|| {
                let mut have: Vec<&String> = named.keys().collect();
                have.sort();
                format!("{} is not a delegate type: no field {n} (has {have:?})", self.ts.ty(ty).name)
            })
        };
        let l = Rc::new(Layout {
            target: slot("_target")?,
            method_ptr: slot("_methodPtr")?,
            method_ptr_aux: slot("_methodPtrAux")?,
            list: slot("_helperObject")?,
            count: slot("_extraData")?,
        });
        self.dl.layouts.insert(ty, l.clone());
        Ok(l)
    }

    /// `System.Delegate.Wrapper`, the element type of an invocation list.
    fn wrapper_type(&mut self) -> R<TypeId> {
        if let Some(t) = self.dl.wrapper {
            return Ok(t);
        }
        let found = (|| {
            let delegate = self.ts.type_named("System", "Delegate")?;
            let def = self.ts.ty(delegate).def?;
            let rid = self.ts.universe.get(def.asm).nested_type(def.rid, "Wrapper")?;
            self.ts.type_from_def(crate::metadata::DefRef { asm: def.asm, rid }).ok()
        })();
        let Some(t) = found else { return Err(self.delegate_fail("System.Delegate.Wrapper is missing from CoreLib".into())) };
        self.dl.wrapper = Some(t);
        Ok(t)
    }

    fn delegate_fail(&mut self, msg: String) -> Value {
        self.exc(RtExc::InvalidProgram(msg))
    }
}

fn field_of(g: &Gc<Obj>, i: u32) -> Value {
    read_field(g, i)
}

fn set_field(g: &Gc<Obj>, i: u32, v: Value) {
    write_field(g, i, &v)
}

fn ptr_of(v: &Value) -> i64 {
    match v {
        Value::NInt(p) => *p,
        _ => 0,
    }
}

/// A delegate object of type `ty`.
fn raw_delegate(rt: &mut Runtime, ty: TypeId) -> R<(Gc<Obj>, Rc<Layout>)> {
    let l = rt.delegate_layout(ty).map_err(|e| rt.delegate_fail(e))?;
    match rt.new_object(ty)? {
        Value::Obj(g) => Ok((g, l)),
        _ => Err(rt.exc(RtExc::NullReference)),
    }
}

/// `new D(target, ptr)`: the delegate `newobj` builds from the `object` and function pointer on
/// the stack (the delegate's runtime-implemented constructor).
pub fn new_delegate(rt: &mut Runtime, ty: TypeId, target: Value, ptr: i64) -> R<Value> {
    let Some(p) = FnPtr::decode(ptr) else {
        return Err(rt.exc(RtExc::InvalidProgram("delegate constructor: bad function pointer".into())));
    };
    let is_static = match p {
        FnPtr::Method(m) => rt.ts.method(m).is_static(),
        FnPtr::Native(_) => true,
        _ => return Err(rt.exc(RtExc::InvalidProgram("delegate constructor: bad function pointer".into()))),
    };
    if !is_static && target.is_null() {
        return Err(rt.exc(RtExc::NullReference));
    }
    let open = is_static && target.is_null();
    bind_delegate(rt, ty, target, p, open)
}

/// Reflection can bind the receiver as the first invoke parameter. Whether
/// the call is open follows from its signature, including for a null target.
pub(crate) fn bind_delegate(rt: &mut Runtime, ty: TypeId, target: Value, p: FnPtr, open: bool) -> R<Value> {
    let (d, l) = raw_delegate(rt, ty)?;
    if open {
        set_field(&d, l.method_ptr, FnPtr::Shuffle.value());
        set_field(&d, l.method_ptr_aux, p.value());
    } else {
        set_field(&d, l.target, target);
        set_field(&d, l.method_ptr, p.value());
    }
    Ok(Value::Obj(d))
}

/// The callable value a function pointer names.
pub fn func_of(rt: &mut Runtime, p: FnPtr) -> R<Value> {
    match p {
        FnPtr::Method(m) => Ok(rt.method_value(m)),
        FnPtr::Native(i) => rt.dl.natives.get(i as usize).cloned().ok_or_else(|| rt.exc(RtExc::InvalidProgram("bad native function pointer".into()))),
        _ => Err(rt.exc(RtExc::InvalidProgram("function pointer is not callable".into()))),
    }
}

/// Resolve a virtual method for hosts that need a method id. Returning
/// the original declaration on failure leaves the choice of error policy
/// to the host. Managed ldvirtftn instead propagates the resolution error.
pub fn virtual_target(rt: &mut Runtime, ty: TypeId, m: MethodId) -> MethodId {
    if rt.ts.method(m).is_virtual() {
        rt.ts.virtual_target(ty, m).unwrap_or(m)
    } else {
        m
    }
}

/// The delegates of a multicast delegate's invocation list, or the delegate itself.
fn invocation_items(rt: &mut Runtime, d: &Value) -> Vec<Value> {
    let Value::Obj(g) = d else { return Vec::new() };
    let ty = unsafe { payload(g).type_id() };
    let Ok(l) = rt.delegate_layout(ty) else { return vec![d.clone()] };
    if FnPtr::decode(ptr_of(&field_of(g, l.method_ptr))) != Some(FnPtr::Multicast) {
        return vec![d.clone()];
    }
    match field_of(g, l.list) {
        Value::Obj(list) => {
            // SAFETY: the list is the `Wrapper[]` `multicast_of` built.
            let o = unsafe { payload(&list) };
            (0..o.len()).map(|i| unsafe { load_elem(o, Store::Ref, i) }).collect()
        }
        _ => Vec::new(),
    }
}

fn multicast_of(rt: &mut Runtime, like: &Value, items: Vec<Value>) -> R<Value> {
    match items.len() {
        0 => return Ok(Value::Null),
        1 => return Ok(items.into_iter().next().unwrap_or_default()),
        _ => {}
    }
    let Value::Obj(src) = like else { return Err(rt.exc(RtExc::NullReference)) };
    let ty = unsafe { payload(src).type_id() };
    let (d, l) = raw_delegate(rt, ty)?;
    let wrapper = rt.wrapper_type()?;
    let list = rt.new_array_of(wrapper, items.len() as i64)?;
    if let Some(o) = crate::objects::obj_of(&list) {
        for (i, v) in items.iter().enumerate() {
            // SAFETY: element `i` is the single reference field of a `Wrapper`.
            unsafe { crate::objects::store(o.body().add(i * 8), Store::Ref, v) };
        }
    }
    set_field(&d, l.method_ptr, FnPtr::Multicast.value());
    set_field(&d, l.method_ptr_aux, FnPtr::Invoke.value());
    set_field(&d, l.count, Value::NInt(items.len() as i64));
    set_field(&d, l.list, list);
    Ok(Value::Obj(d))
}

/// Whether two single-cast delegates call the same method on the same target.
fn same_call(rt: &mut Runtime, a: &Value, b: &Value) -> bool {
    let (Value::Obj(x), Value::Obj(y)) = (a, b) else { return false };
    let (tx, ty) = unsafe { (payload(x).type_id(), payload(y).type_id()) };
    if tx != ty {
        return false;
    }
    let Ok(l) = rt.delegate_layout(tx) else { return false };
    [l.method_ptr, l.method_ptr_aux].iter().all(|&i| ptr_of(&field_of(x, i)) == ptr_of(&field_of(y, i)))
        && field_of(x, l.target).identity() == field_of(y, l.target).identity()
}

fn combine_impl(rt: &mut Runtime, a: &[Value]) -> R<Value> {
    let (this, follow) = (&a[0], a.get(1).cloned().unwrap_or_default());
    if follow.is_null() {
        return Ok(this.clone());
    }
    let mut items = invocation_items(rt, this);
    items.extend(invocation_items(rt, &follow));
    multicast_of(rt, this, items)
}

fn remove_impl(rt: &mut Runtime, a: &[Value]) -> R<Value> {
    let (this, value) = (&a[0], a.get(1).cloned().unwrap_or_default());
    if value.is_null() {
        return Ok(this.clone());
    }
    let mut items = invocation_items(rt, this);
    let remove = invocation_items(rt, &value);
    if remove.is_empty() || remove.len() > items.len() {
        return Ok(this.clone());
    }
    for start in (0..=items.len() - remove.len()).rev() {
        if remove.iter().enumerate().all(|(k, r)| same_call(rt, &items[start + k], r)) {
            items.drain(start..start + remove.len());
            return multicast_of(rt, this, items);
        }
    }
    Ok(this.clone())
}

fn multicast_equals(rt: &mut Runtime, a: &[Value]) -> R<Value> {
    let (x, y) = (&a[0], a.get(1).cloned().unwrap_or_default());
    if y.is_null() {
        return Ok(Value::bool(false));
    }
    if x.identity() == y.identity() {
        return Ok(Value::bool(true));
    }
    let (xi, yi) = (invocation_items(rt, x), invocation_items(rt, &y));
    Ok(Value::bool(xi.len() == yi.len() && xi.iter().zip(&yi).all(|(p, q)| same_call(rt, p, q))))
}

/// The managed method a delegate (the last of a multicast delegate's invocation list) calls.
pub fn delegate_method(rt: &mut Runtime, d: &Value) -> Option<MethodId> {
    let items = invocation_items(rt, d);
    let Value::Obj(g) = items.last()? else { return None };
    let ty = unsafe { payload(g).type_id() };
    let l = rt.delegate_layout(ty).ok()?;
    let mut ptr = FnPtr::decode(ptr_of(&field_of(g, l.method_ptr)))?;
    if ptr == FnPtr::Shuffle {
        ptr = FnPtr::decode(ptr_of(&field_of(g, l.method_ptr_aux)))?;
    }
    match ptr {
        FnPtr::Method(m) => Some(m),
        _ => None,
    }
}

fn single_target(rt: &mut Runtime, d: &Value) -> Value {
    let Value::Obj(g) = d else { return Value::Null };
    let ty = unsafe { payload(g).type_id() };
    let Ok(l) = rt.delegate_layout(ty) else { return Value::Null };
    if ptr_of(&field_of(g, l.method_ptr_aux)) == 0 {
        field_of(g, l.target)
    } else {
        Value::Null
    }
}

fn has_single_target(rt: &mut Runtime, a: &[Value]) -> R<Value> {
    Ok(Value::bool(invocation_items(rt, &a[0]).len() <= 1))
}

/// Delegate.Target of the last method of the invocation list.
pub fn delegate_target(rt: &mut Runtime, d: &Value) -> Value {
    get_target(rt, std::slice::from_ref(d)).unwrap_or_default()
}

fn get_target(rt: &mut Runtime, a: &[Value]) -> R<Value> {
    let items = invocation_items(rt, &a[0]);
    Ok(match items.last() {
        Some(last) => single_target(rt, last),
        None => Value::Null,
    })
}

fn try_get_at(rt: &mut Runtime, a: &[Value]) -> R<Value> {
    let index = a.get(1).and_then(Value::as_i4).unwrap_or(-1);
    let items = invocation_items(rt, &a[0]);
    Ok(usize::try_from(index).ok().and_then(|i| items.get(i).cloned()).unwrap_or_default())
}
fn not_supported(rt: &mut Runtime, _: &[Value]) -> R<Value> {
    Err(rt.exc(RtExc::Internal("System.PlatformNotSupportedException: Operation is not supported.".into())))
}

fn runtime_ctor(rt: &mut Runtime, a: &[Value]) -> R<Value> {
    let Value::Obj(this) = &a[0] else { return Err(rt.exc(RtExc::NullReference)) };
    let ty = unsafe { payload(this).type_id() };
    let target = a.get(1).cloned().unwrap_or_default();
    let ptr = ptr_of(a.get(2).unwrap_or(&Value::Null));
    let built = new_delegate(rt, ty, target, ptr)?;
    let (Value::Obj(b), l) = (&built, rt.delegate_layout(ty).map_err(|e| rt.delegate_fail(e))?) else { return Ok(Value::Null) };
    for i in [l.target, l.method_ptr, l.method_ptr_aux] {
        set_field(this, i, field_of(b, i));
    }
    Ok(Value::Null)
}

/// The native replacing a CoreLib method of `System.Delegate` / `System.MulticastDelegate`.
pub fn replacement(key: &str) -> Option<NativeEntry> {
    Some(match key {
        "System.Delegate::CombineImpl(?)" => combine_impl,
        "System.Delegate::RemoveImpl(?)" => remove_impl,
        "System.Delegate::Equals(object)" => multicast_equals,
        "System.Delegate::get_HasSingleTarget()" => has_single_target,
        "System.Delegate::get_Target()" => get_target,
        "System.Delegate::TryGetAt(i4)" => try_get_at,
        _ => return None,
    })
}

/// The value of a method the runtime itself implements on a delegate type: the constructor (also
/// reachable through a generic `newobj`) and `BeginInvoke` / `EndInvoke`, which .NET Core does not
/// support either. `Invoke` is run by [`invoke`], not through this value.
pub fn runtime_method(rt: &mut Runtime, m: MethodId) -> Option<Value> {
    let md = rt.ts.method(m);
    if md.imp != MethodImpl::NoBody || !rt.is_delegate_type(md.owner) {
        return None;
    }
    let f: NativeEntry = match md.name {
        ".ctor" => runtime_ctor,
        "BeginInvoke" | "EndInvoke" => not_supported,
        "Invoke" => invoke_native,
        _ => return None,
    };
    let name = rt.ts.method_name(m);
    Some(Value::Func(alloc(NO_TYPE, ObjData::Native(crate::heap::NativeFn { f, name: name.into() }))))
}

fn invoke_native(rt: &mut Runtime, a: &[Value]) -> R<Value> {
    let th = rt.th;
    // SAFETY: `th` is the thread the native runs on.
    lumen_vm::bytecode::call1(rt, unsafe { &mut *th }, a[0].clone(), &a[1..])
}

/// `callvirt D::Invoke` (and any call of a delegate object): rewrite the call window to call the
/// delegate's method, or run a multicast list.
pub fn invoke(rt: &mut Runtime, th: &mut VmThread, call: NativeCall, d: Gc<Obj>) -> R<CallOther> {
    let ty = unsafe { payload(&d).type_id() };
    if ty == NO_TYPE {
        return invoke_op(rt, th, call, &d);
    }
    let l = rt.delegate_layout(ty).map_err(|e| rt.delegate_fail(e))?;
    let (target, ptr, aux) = (field_of(&d, l.target), ptr_of(&field_of(&d, l.method_ptr)), ptr_of(&field_of(&d, l.method_ptr_aux)));
    let nargs = call.nargs;
    match FnPtr::decode(ptr) {
        Some(FnPtr::Multicast) => {
            let items = invocation_items(rt, &Value::Obj(d));
            let args: Vec<Value> = th.args(&call).to_vec();
            let mut last = Value::Null;
            for item in items {
                last = lumen_vm::bytecode::call1(rt, th, item, &args)?;
            }
            th.push(last);
            Ok(CallOther::Return(1))
        }
        Some(FnPtr::Shuffle) => {
            let Some(mut p) = FnPtr::decode(aux) else { return Err(rt.delegate_fail("delegate has no method".into())) };
            if let FnPtr::Method(m) = p {
                if !rt.ts.method(m).is_static() && rt.ts.method(m).is_virtual() && !rt.on_value_type(m) {
                    // An open virtual delegate can see a different override
                    // on every invocation, including a boxed implementation.
                    let Some(receiver) = th.args(&call).first() else { return rt.null_ref() };
                    let Some(ty) = rt.type_of_value(receiver) else { return rt.null_ref() };
                    let (method, unbox) = rt.resolve_virtual_call(ty, m)?;
                    if unbox {
                        let Some(o) = crate::objects::obj_of(receiver) else { return rt.null_ref() };
                        let mut args = th.args(&call).to_vec();
                        args[0] = Value::Ptr(o.body() as usize);
                        let f = rt.method_value(method);
                        // The original argument still roots the receiver.
                        let result = lumen_vm::bytecode::call1(rt, th, f, &args)?;
                        th.push(result);
                        return Ok(CallOther::Return(1));
                    }
                    p = FnPtr::Method(method);
                }
            }
            let f = func_of(rt, p)?;
            th.set_callee(&call, f);
            Ok(CallOther::Retry { nargs })
        }
        Some(p @ (FnPtr::Method(_) | FnPtr::Native(_))) => {
            let f = func_of(rt, p)?;
            if let (FnPtr::Method(m), Some(o)) = (p, crate::objects::obj_of(&target)) {
                if rt.on_value_type(m) {
                    // A temporary delegate can be the sole owner of its boxed
                    // receiver. Replacing the callee and retrying would drop
                    // the box before the method dereferences its raw `this`.
                    let mut args = Vec::with_capacity(nargs + 1);
                    args.push(Value::Ptr(o.body() as usize));
                    args.extend_from_slice(th.args(&call));
                    let result = lumen_vm::bytecode::call1(rt, th, f, &args);
                    drop(target);
                    th.push(result?);
                    return Ok(CallOther::Return(1));
                }
            }
            th.set_callee(&call, f);
            th.set_top(call.func + 1 + nargs + 1);
            let slots = th.slots_mut(call.func + 1, nargs + 1);
            slots.rotate_right(1);
            slots[0] = target;
            Ok(CallOther::Retry { nargs: nargs + 1 })
        }
        _ => Err(rt.delegate_fail("delegate has no method".into())),
    }
}

/// A call of an `ObjData::Op` object: a closure the runtime itself made, called with the window's
/// arguments.
fn invoke_op(rt: &mut Runtime, th: &mut VmThread, call: NativeCall, d: &Gc<Obj>) -> R<CallOther> {
    let f = match unsafe { payload(d).data() } {
        ObjData::Op(f) => f.clone(),
        _ => return Err(rt.exc(RtExc::InvalidProgram("a value of type object is not callable".into()))),
    };
    let args: Vec<Value> = th.args(&call).to_vec();
    let v = f(rt, &args)?;
    th.push(v);
    Ok(CallOther::Return(1))
}

/// The `ext` handler of `LDFTN`, `LDVIRTFTN` and `NEWDELEGATE`.
pub fn ext(rt: &mut Runtime, th: &mut VmThread, cx: lumen_vm::bytecode::ExtCtx<'_, Runtime>) -> R<()> {
    use crate::extops;
    let i = cx.insn;
    let base = cx.base;
    let v = match i.opcode() {
        extops::LDFTN => match i.b() as i64 {
            TAG_METHOD => FnPtr::Method(MethodId(i.aux)).value(),
            _ => FnPtr::Native(i.aux).value(),
        },
        extops::LDVIRTFTN => {
            let this = th.slot(base + i.b());
            let Some(ty) = rt.type_of_value(this) else { return rt.null_ref() };
            let decl = MethodId(i.aux);
            let method = if rt.ts.method(decl).is_virtual() {
                rt.resolve_virtual_call(ty, decl)?.0
            } else {
                decl
            };
            FnPtr::Method(method).value()
        }
        extops::NEWDELEGATE => {
            let target = th.slot(base + i.b()).clone();
            let ptr = ptr_of(th.slot(base + i.c()));
            new_delegate(rt, TypeId(i.aux), target, ptr)?
        }
        op => return Err(rt.exc(RtExc::InvalidProgram(format!("unknown delegate opcode {op}")))),
    };
    th.set_slot(base + i.a(), v);
    Ok(())
}

/// The tag `LDFTN` carries in its `B` operand for a managed method.
pub const LDFTN_METHOD: u8 = TAG_METHOD as u8;
/// The tag `LDFTN` carries in its `B` operand for a native.
pub const LDFTN_NATIVE: u8 = TAG_NATIVE as u8;

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::Path;

    use super::*;
    use crate::heap::NativeFn;
    use crate::metadata::Universe;

    #[test]
    fn function_pointers_round_trip() {
        for p in [FnPtr::Method(MethodId(0)), FnPtr::Method(MethodId(123_456)), FnPtr::Native(7), FnPtr::Shuffle, FnPtr::Multicast, FnPtr::Invoke] {
            assert_eq!(FnPtr::decode(p.encode()), Some(p));
        }
        assert_eq!(FnPtr::decode(0), None);
        assert_ne!(FnPtr::Method(MethodId(0)).encode(), 0);
    }

    fn n_add(_: &mut Runtime, a: &[Value]) -> R<Value> {
        Ok(Value::i4(a[0].as_i4().unwrap_or(0) + a[1].as_i4().unwrap_or(0)))
    }

    fn n_one(rt: &mut Runtime, _: &[Value]) -> R<Value> {
        rt.write_out("one\n");
        Ok(Value::i4(1))
    }

    fn n_two(rt: &mut Runtime, _: &[Value]) -> R<Value> {
        rt.write_out("two\n");
        Ok(Value::i4(2))
    }

    fn n_closed(rt: &mut Runtime, a: &[Value]) -> R<Value> {
        rt.write_out(&format!("closed over {:?} with {}\n", crate::objects::text_of(&a[0]), a.len() - 1));
        Ok(Value::Null)
    }

    fn native(rt: &mut Runtime, f: NativeEntry) -> i64 {
        let v = Value::Func(alloc(NO_TYPE, ObjData::Native(NativeFn { f, name: "t".into() })));
        rt.native_fnptr(v).encode()
    }

    /// A runtime that can see CoreLib (the tests need an installed .NET), and what it printed.
    fn rt_with_corelib() -> Option<(Runtime, Rc<RefCell<String>>, TypeId)> {
        let mut rt = Runtime::new(Universe::new());
        rt.ts.universe.configure_for(Path::new("app.dll"));
        let action = rt.ts.type_named("System", "Action")?;
        let out = Rc::new(RefCell::new(String::new()));
        let sink = out.clone();
        rt.capture_output(Box::new(move |s| sink.borrow_mut().push_str(s)));
        Some((rt, out, action))
    }

    fn skipped() {
        eprintln!("skipped: no .NET framework found");
    }

    fn call(rt: &mut Runtime, f: &Value, args: &[Value]) -> R<Value> {
        let th = rt.th;
        // SAFETY: the main thread, not running.
        lumen_vm::bytecode::call1(rt, unsafe { &mut *th }, f.clone(), args)
    }

    #[test]
    fn static_closed_and_null_delegates_invoke() {
        let Some((mut rt, out, action)) = rt_with_corelib() else { return skipped() };
        let add = native(&mut rt, n_add);
        let d = new_delegate(&mut rt, action, Value::Null, add).unwrap_or_else(|e| panic!("{}", rt.exception_text(&e)));
        assert_eq!(call(&mut rt, &d, &[Value::i4(3), Value::i4(4)]).unwrap().as_i4(), Some(7));

        let closed = native(&mut rt, n_closed);
        let target = rt.intern("self").unwrap();
        let d = new_delegate(&mut rt, action, target, closed).unwrap();
        call(&mut rt, &d, &[Value::i4(1), Value::i4(2)]).unwrap();
        assert_eq!(&*out.borrow(), "closed over Some(\"self\") with 2\n");

        let err = call(&mut rt, &Value::Null, &[]).unwrap_err();
        assert!(rt.exception_text(&err).contains("NullReference"));
    }

    #[test]
    fn multicast_combines_removes_and_runs_in_order() {
        let Some((mut rt, out, action)) = rt_with_corelib() else { return skipped() };
        let (p1, p2) = (native(&mut rt, n_one), native(&mut rt, n_two));
        let one = new_delegate(&mut rt, action, Value::Null, p1).unwrap();
        let two = new_delegate(&mut rt, action, Value::Null, p2).unwrap();

        let both = combine_impl(&mut rt, &[one.clone(), two.clone()]).unwrap();
        assert_eq!(invocation_items(&mut rt, &both).len(), 2);
        assert_eq!(has_single_target(&mut rt, std::slice::from_ref(&both)).unwrap().as_i4(), Some(0));
        assert_eq!(call(&mut rt, &both, &[]).unwrap().as_i4(), Some(2));
        assert_eq!(&*out.borrow(), "one\ntwo\n");

        let three = combine_impl(&mut rt, &[both.clone(), one.clone()]).unwrap();
        assert_eq!(invocation_items(&mut rt, &three).len(), 3);
        let flat = combine_impl(&mut rt, &[three.clone(), both.clone()]).unwrap();
        assert_eq!(invocation_items(&mut rt, &flat).len(), 5);

        let without_last_one = remove_impl(&mut rt, &[three.clone(), one.clone()]).unwrap();
        let items = invocation_items(&mut rt, &without_last_one);
        assert!(items.len() == 2 && same_call(&mut rt, &items[0], &one) && same_call(&mut rt, &items[1], &two));

        let single = remove_impl(&mut rt, &[both.clone(), one.clone()]).unwrap();
        assert!(same_call(&mut rt, &single, &two) && invocation_items(&mut rt, &single).len() == 1);
        assert!(remove_impl(&mut rt, &[one.clone(), one.clone()]).unwrap().is_null());
        let unchanged = remove_impl(&mut rt, &[both.clone(), Value::Null]).unwrap();
        assert_eq!(unchanged.identity(), both.identity());

        let same = combine_impl(&mut rt, &[one.clone(), two.clone()]).unwrap();
        assert_eq!(multicast_equals(&mut rt, &[both.clone(), same]).unwrap().as_i4(), Some(1));
        assert_eq!(multicast_equals(&mut rt, &[both.clone(), one.clone()]).unwrap().as_i4(), Some(0));
        assert_eq!(try_get_at(&mut rt, &[both.clone(), Value::i4(1)]).unwrap().identity(), items_identity(&mut rt, &both, 1));
        assert!(try_get_at(&mut rt, &[both, Value::i4(2)]).unwrap().is_null());
    }

    #[test]
    fn the_runtime_constructor_fills_an_allocated_delegate() {
        let Some((mut rt, out, action)) = rt_with_corelib() else { return skipped() };
        let ctor = rt.ts.method_named(action, ".ctor", 2).expect("Action..ctor");
        let begin = rt.ts.method_named(action, "BeginInvoke", 2).expect("Action.BeginInvoke");
        let (ctor_fn, begin_fn) = (rt.method_value(ctor), rt.method_value(begin));
        let this = rt.new_object(action).unwrap();
        let one = native(&mut rt, n_one);
        call(&mut rt, &ctor_fn, &[this.clone(), Value::Null, Value::NInt(one)]).unwrap();
        call(&mut rt, &this, &[]).unwrap();
        assert_eq!(&*out.borrow(), "one\n");
        let err = call(&mut rt, &begin_fn, &[this, Value::Null, Value::Null]).unwrap_err();
        assert!(rt.exception_text(&err).contains("PlatformNotSupported"));
    }
    fn items_identity(rt: &mut Runtime, d: &Value, i: usize) -> usize {
        invocation_items(rt, d)[i].identity()
    }
}
