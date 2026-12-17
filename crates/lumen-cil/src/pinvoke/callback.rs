//! Native code calling managed code: delegates passed as function pointers and
//! `[UnmanagedCallersOnly]` methods, through callback thunks that land in [`dispatch`].
//!
//! Every callback is an entry of `State::callbacks`; its thunk passes the entry's index as the
//! context word. A callback runs on the runtime of the P/Invoke call in progress on its thread
//! (`CURRENT`); native code that calls back from another thread, or outside any call, gets 0. An
//! exception that escapes the managed callee is kept and rethrown when the outer P/Invoke returns.
//! Callbacks live as long as the runtime and keep their delegate alive.

use std::rc::Rc;

use lumen_codegen::ffi::{self, AggArg, AggRet};

use super::call::{bool_bits, bool_of_bits, int_bits, int_value, read_piece, word, write_piece, Stub};
use super::layout::{CharSet, NativeLayout};
use super::plan::{self, Arg, Mode, Plan, RefKind, Ret};
use super::strings;
use super::CURRENT;
use crate::corelib::mem;
use crate::generics::GenericArgs;
use crate::objects::obj_of;
use crate::runtime::{RtExc, Runtime};
use crate::types::{MethodId, Store, TypeId};
use crate::value::{Value, W};

type R<T> = Result<T, Value>;

pub(crate) struct Callback {
    /// The delegate or method value to call.
    target: Value,
    plan: Rc<Plan>,
    thunk: ffi::Thunk,
}

/// Read only metadata while building a thunk. The fixed argument is the
/// calling convention. The supported 64-bit ABIs use a single convention
/// for Winapi, cdecl and stdcall.
fn delegate_options(rt: &Runtime, ty: TypeId) -> Result<(CharSet, bool), String> {
    let Some(blob) = rt.ts.type_attribute_blob(ty, "System.Runtime.InteropServices.UnmanagedFunctionPointerAttribute") else {
        return Ok((CharSet::Ansi, false));
    };
    const INVALID: &str = "invalid UnmanagedFunctionPointerAttribute";
    let mut reader = crate::metadata::attribute::Reader::new(&blob).ok_or(INVALID)?;
    let convention = reader.u32().ok_or(INVALID)?;
    if !(1..=3).contains(&convention) {
        return Err(format!("unsupported native calling convention {convention}"));
    }
    let (mut charset, mut last_error) = (CharSet::Ansi, false);
    for _ in 0..reader.u16().ok_or(INVALID)? {
        let arg = reader.named().ok_or(INVALID)?;
        match (arg.name, arg.tag) {
            ("CharSet", 0x55) if arg.enum_name.and_then(|s| s.split(',').next()) == Some("System.Runtime.InteropServices.CharSet") => {
                charset = match reader.u32().ok_or(INVALID)? {
                    0..=2 => CharSet::Ansi,
                    3 => CharSet::Unicode,
                    4 => CharSet::auto(),
                    _ => return Err(INVALID.into()),
                };
            }
            ("SetLastError", 0x02) => last_error = reader.u8().ok_or(INVALID)? != 0,
            ("BestFitMapping" | "ThrowOnUnmappableChar", 0x02) => { reader.u8().ok_or(INVALID)?; }
            _ => return Err(INVALID.into()),
        }
    }
    Ok((charset, last_error))
}

fn delegate_plan(rt: &mut Runtime, ty: TypeId) -> Result<(Plan, bool), String> {
    let invoke = rt.ts.ty(ty).methods.iter().copied().find(|&m| rt.ts.method(m).name == "Invoke").ok_or_else(|| format!("'{}' has no Invoke method", rt.ts.ty(ty).name))?;
    let (asm, rid, sig) = {
        let md = rt.ts.method(invoke);
        (md.asm, md.rid, md.sig().clone())
    };
    let generic = GenericArgs { class: rt.ts.ty(ty).generic_args.clone(), method: Vec::new() };
    let (charset, last_error) = delegate_options(rt, ty)?;
    let plan = plan::build(rt, asm, &sig, &generic, Some(rid), charset, Mode::Full)?;
    Ok((plan, last_error))
}

fn marshal_error(rt: &mut Runtime, what: &str, e: String) -> Value {
    crate::bind::throw(rt, "System.Runtime.InteropServices.MarshalDirectiveException", &format!("Cannot marshal {what}: {e}"))
}

fn register(rt: &mut Runtime, target: Value, plan: Plan) -> Result<usize, String> {
    plan.check_callback()?;
    let index = rt.pinv.callbacks.len();
    let thunk = ffi::callback_thunk(&plan.sig, index as u64, dispatch)?;
    rt.pinv.thunk_owner.insert(thunk.entry(), index);
    rt.pinv.callbacks.push(Callback { target, plan: Rc::new(plan), thunk });
    Ok(index)
}

/// The function pointer native code calls `d` through (`Marshal.GetFunctionPointerForDelegate`).
pub(crate) fn delegate_pointer(rt: &mut Runtime, d: &Value) -> R<u64> {
    let id = d.identity();
    if let Some(&p) = rt.pinv.native_delegates.get(&id) {
        return Ok(p);
    }
    if let Some(&i) = rt.pinv.delegate_callbacks.get(&id) {
        return Ok(rt.pinv.callbacks[i].thunk.entry());
    }
    let Some(ty) = rt.type_of_value(d) else { return rt.null_ref() };
    let (plan, _) = delegate_plan(rt, ty).map_err(|e| marshal_error(rt, "a delegate", e))?;
    let i = register(rt, d.clone(), plan).map_err(|e| marshal_error(rt, "a delegate", e))?;
    rt.pinv.delegate_callbacks.insert(id, i);
    Ok(rt.pinv.callbacks[i].thunk.entry())
}

/// A delegate of type `ty` that calls the native function at `p`
/// (`Marshal.GetDelegateForFunctionPointer`); the delegate a pointer came from, for a pointer of
/// one of its callbacks.
pub(crate) fn delegate_for_pointer(rt: &mut Runtime, p: u64, ty: TypeId) -> R<Value> {
    if let Some(&i) = rt.pinv.thunk_owner.get(&p) {
        let target = rt.pinv.callbacks[i].target.clone();
        if rt.type_of_value(&target) == Some(ty) {
            return Ok(target);
        }
    }
    let (plan, set_last_error) = delegate_plan(rt, ty).map_err(|e| marshal_error(rt, "a delegate", e))?;
    let thunk = super::thunk_for(rt, &plan.sig)?;
    let stub = Rc::new(Stub { target: p, plan: Rc::new(plan), thunk, set_last_error });
    let d = crate::delegates::op_delegate(rt, ty, Rc::new(move |rt: &mut Runtime, args: &[Value]| super::call::invoke(rt, &stub, args)))?;
    rt.pinv.native_delegates.insert(d.identity(), p);
    rt.pinv.native_delegate_values.push(d.clone());
    Ok(d)
}

/// The native entry point of `[UnmanagedCallersOnly]` method `m` (what `ldftn` of it gives).
pub(crate) fn unmanaged_entry(rt: &mut Runtime, m: MethodId) -> Result<u64, String> {
    if let Some(&i) = rt.pinv.method_callbacks.get(&m) {
        return Ok(rt.pinv.callbacks[i].thunk.entry());
    }
    let (asm, rid, sig, is_static, owner) = {
        let md = rt.ts.method(m);
        (md.asm, md.rid, md.sig().clone(), md.is_static(), md.owner)
    };
    let generic = GenericArgs { class: rt.ts.ty(owner).generic_args.clone(), method: Vec::new() };
    if !is_static {
        return Err(format!("[UnmanagedCallersOnly] method {} is not static", rt.ts.method_name(m)));
    }
    let plan = plan::build(rt, asm, &sig, &generic, Some(rid), CharSet::Ansi, Mode::Blittable)?;
    let f = rt.method_value(m);
    let i = register(rt, f, plan)?;
    rt.pinv.method_callbacks.insert(m, i);
    Ok(rt.pinv.callbacks[i].thunk.entry())
}

#[derive(Default)]
struct Arguments {
    temps: Vec<Box<[u64]>>,
    // Managed backing storage keeps embedded references visible throughout
    // reentrant calls, including a collection or an exception in the callback.
    roots: Vec<Value>,
    output: Vec<CopyBack>,
}

enum CopyBack {
    Array { value: Value, native: usize },
    Struct { layout: Rc<NativeLayout>, managed: usize, native: usize, replace: bool },
    Str { managed: usize, native: usize, enc: strings::Enc, replace: bool },
}

impl Arguments {
    fn storage(&mut self, rt: &mut Runtime, layout: &NativeLayout) -> R<usize> {
        if layout.blittable {
            let mut buf = vec![0u64; (layout.managed_size as usize).div_ceil(8).max(1)].into_boxed_slice();
            let at = buf.as_mut_ptr() as usize;
            self.temps.push(buf);
            return Ok(at);
        }
        let value = rt.new_object(layout.ty)?;
        let at = obj_of(&value).expect("a managed struct").body() as usize;
        self.roots.push(value);
        Ok(at)
    }

    fn copy_back(&self, rt: &mut Runtime) -> R<()> {
        for output in &self.output {
            match output {
                CopyBack::Struct { layout, managed, native, replace } => {
                    if *replace {
                        layout.destroy(*native);
                    }
                    layout.transfer_native(rt, *managed, *native)?;
                }
                CopyBack::Str { managed, native, enc, replace } => {
                    // SAFETY: the holder roots an initialized managed slot.
                    let value = unsafe { mem::load(*managed, Store::Ref) };
                    let replacement = strings::task_string(rt, &value, *enc)?;
                    // SAFETY: [In, Out] transfers the initial task allocation.
                    // An [Out] slot is writable but may be uninitialized.
                    unsafe {
                        if *replace {
                            mem::task::free(mem::read::<usize>(*native));
                        }
                        mem::write(*native, replacement);
                    }
                }
                CopyBack::Array { value, native } => {
                    let o = obj_of(value).expect("managed callback array");
                    // SAFETY: the incoming LPArray is writable for exactly
                    // the validated element count. Arrays cannot be resized.
                    unsafe { crate::corelib::mem::copy(*native, o.body() as usize, o.body_size()) };
                }
            }
        }
        Ok(())
    }
}

/// SizeParamIndex counts managed parameters. A hidden return buffer and
/// structs split across registers change the corresponding native word.
fn array_count(plan: &Plan, raw: &[u64], index: Option<u32>, count: Option<u32>) -> Option<i64> {
    let mut length = i64::from(count.unwrap_or(0));
    if let Some(i) = index {
        let i = i as usize;
        let Arg::Int { size, signed } = *plan.params.get(i)? else { return None };
        let mut slot = usize::from(matches!(plan.ret, Ret::Struct { pass: AggRet::Hidden, .. }));
        for arg in &plan.params[..i] {
            slot += match arg {
                Arg::Struct { pass: AggArg::Regs(pieces), .. } => pieces.len(),
                _ => 1,
            };
        }
        let n = int_value(*raw.get(slot)?, size, signed).as_integer()?;
        if n < 0 {
            return None;
        }
        length = length.checked_add(n)?;
    }
    (length <= i32::MAX as i64).then_some(length)
}

/// The managed argument for the native words of one parameter, from `raw[*k..]`.
fn managed_arg(rt: &mut Runtime, plan: &Plan, a: &Arg, raw: &[u64], k: &mut usize, frame: &mut Arguments) -> R<Value> {
    let mut next = || {
        let w = raw.get(*k).copied().unwrap_or(0);
        *k += 1;
        w
    };
    Ok(match a {
        Arg::Int { size, signed } => int_value(next(), *size, *signed),
        Arg::F32 => Value::R4(W(f32::from_bits(next() as u32))),
        Arg::F64 => Value::R8(f64::from_bits(next())),
        Arg::Word { ptr: true } | Arg::Ref { kind: RefKind::Direct, .. } => Value::Ptr(next() as usize),
        Arg::Word { ptr: false } => Value::NInt(next() as i64),
        Arg::Bool(w) => Value::bool(bool_of_bits(next(), *w)),
        Arg::AnsiChar => Value::i4(next() as u8 as i32),
        Arg::Str(enc) => {
            let p = next() as usize;
            strings::from_c_string(rt, p, *enc)?
        }
        Arg::Array { elem, count, index, copy_in, copy_out } => {
            let native = next() as usize;
            if native == 0 {
                return Ok(Value::Null);
            }
            let Some(len) = array_count(plan, raw, *index, *count) else {
                return Err(marshal_error(rt, "an array", "invalid native element count".into()));
            };
            let value = rt.new_array_of(*elem, len)?;
            if *copy_in {
                let o = obj_of(&value).expect("managed callback array");
                // SAFETY: LPArray supplies this many contiguous elements,
                // and the plan accepts only matching blittable layouts.
                unsafe { crate::corelib::mem::copy(o.body() as usize, native, o.body_size()) };
            }
            if *copy_out {
                frame.output.push(CopyBack::Array { value: value.clone(), native });
            }
            value
        }
        Arg::Ref { kind: RefKind::Str(enc), copy_in, copy_out } => {
            let native = next() as usize;
            if native == 0 {
                return rt.null_ref();
            }
            let initial = if *copy_in {
                // SAFETY: [In] supplies an initialized pointer slot.
                strings::from_c_string(rt, unsafe { mem::read(native) }, *enc)?
            } else {
                Value::Null
            };
            let (holder, managed) = rt.reference_slot(&initial)?;
            frame.roots.push(holder);
            if *copy_out {
                frame.output.push(CopyBack::Str { managed, native, enc: *enc, replace: *copy_in });
            }
            Value::Ptr(managed)
        }
        Arg::Ref { kind: RefKind::Struct(layout), copy_in, copy_out } => {
            let native = next() as usize;
            if native == 0 {
                return Ok(Value::Ptr(0));
            }
            let managed = frame.storage(rt, layout)?;
            if *copy_in {
                layout.to_managed(rt, native, managed)?;
            }
            if *copy_out {
                frame.output.push(CopyBack::Struct { layout: layout.clone(), managed, native, replace: *copy_in });
            }
            Value::Ptr(managed)
        }
        Arg::Struct { layout, pass } => {
            let native = match pass {
                AggArg::Regs(pieces) => {
                    let mut buf = vec![0u64; (layout.size as usize).div_ceil(8).max(1)].into_boxed_slice();
                    let at = buf.as_mut_ptr() as usize;
                    for p in pieces {
                        // SAFETY: `buf` holds the struct's `size` bytes; pieces lie inside.
                        unsafe { write_piece(at, p, next()) };
                    }
                    frame.temps.push(buf);
                    at
                }
                AggArg::ByRef => next() as usize,
            };
            let m = frame.storage(rt, layout)?;
            layout.to_managed(rt, native, m)?;
            Value::Ptr(m)
        }
        _ => return Err(rt.exc(RtExc::Internal("a callback parameter that cannot be marshaled".into()))),
    })
}

/// The native result word for the managed result `v`.
fn native_ret(rt: &mut Runtime, ret: &Ret, v: &Value, hidden: Option<usize>) -> R<u64> {
    Ok(match ret {
        Ret::Void => 0,
        Ret::Int { size, signed } => int_bits(v, *size, *signed),
        Ret::F32 => (v.as_float().unwrap_or(0.0) as f32).to_bits() as u64,
        Ret::F64 => v.as_float().unwrap_or(0.0).to_bits(),
        Ret::Word { .. } => word(v),
        Ret::Bool(w) => bool_bits(v.as_integer().is_some_and(|x| x != 0), *w),
        Ret::AnsiChar => strings::ansi_byte(v.as_integer().unwrap_or(0) as u16) as u64,
        Ret::Struct { layout, pass } => {
            let m = word(v) as usize;
            let mut tmp = vec![0u64; (layout.size as usize).div_ceil(8).max(1)];
            let native = match (pass, hidden) {
                (AggRet::Hidden, Some(p)) => p,
                _ => tmp.as_mut_ptr() as usize,
            };
            if m != 0 {
                layout.transfer_native(rt, m, native)?;
            }
            match pass {
                AggRet::Reg(piece) => {
                    // SAFETY: `native` holds the struct's `size` bytes.
                    unsafe { read_piece(native, piece) }
                }
                AggRet::Hidden => native as u64,
            }
        }
        Ret::Str(enc) => strings::task_string(rt, v, *enc)? as u64,
        Ret::SafeHandle(_) | Ret::Delegate(_) => return Err(rt.exc(RtExc::Internal("a callback result that cannot be marshaled".into()))),
    })
}

fn run(rt: &mut Runtime, index: usize, raw: &[u64]) -> R<u64> {
    let Some(cb) = rt.pinv.callbacks.get(index) else { return Err(rt.exc(RtExc::Internal("unknown callback".into()))) };
    let (target, plan) = (cb.target.clone(), cb.plan.clone());
    let mut k = 0;
    let hidden = match &plan.ret {
        Ret::Struct { pass: AggRet::Hidden, .. } => {
            k = 1;
            raw.first().map(|&p| p as usize)
        }
        _ => None,
    };
    let mut frame = Arguments::default();
    let mut args = Vec::with_capacity(plan.params.len());
    for a in &plan.params {
        args.push(managed_arg(rt, &plan, a, raw, &mut k, &mut frame)?);
    }
    let r = rt.call_func(target, &args)?;
    frame.copy_back(rt)?;
    native_ret(rt, &plan.ret, &r, hidden)
}

/// Where every callback thunk lands.
unsafe extern "C" fn dispatch(
    ctx: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
    a6: u64,
    a7: u64,
    a8: u64,
    a9: u64,
    a10: u64,
    a11: u64,
    a12: u64,
    a13: u64,
    a14: u64,
    a15: u64,
) -> u64 {
    let raw = [a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12, a13, a14, a15];
    let p = CURRENT.with(|c| c.get());
    if p.is_null() {
        return 0;
    }
    // SAFETY: `CURRENT` is the runtime of the P/Invoke call in progress on this thread, which
    // does not touch it until the native code returns.
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(unsafe { &mut *p }, ctx as usize, &raw)));
    // SAFETY: as above.
    let rt = unsafe { &mut *p };
    match r {
        Ok(Ok(bits)) => bits,
        Ok(Err(e)) => {
            rt.pinv.pending.get_or_insert(e);
            0
        }
        Err(_) => {
            let e = rt.exc(RtExc::Internal("a callback from native code panicked".into()));
            rt.pinv.pending.get_or_insert(e);
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_without_a_runtime_returns_zero() {
        // SAFETY: no runtime is current, so `dispatch` reads nothing.
        assert_eq!(unsafe { dispatch(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16) }, 0);
    }
}
