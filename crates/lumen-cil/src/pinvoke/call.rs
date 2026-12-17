//! Calling a native function through a marshalling plan.

use std::rc::Rc;

use lumen_codegen::ffi::{AggArg, AggRet, Piece, Thunk};

use super::layout::{read_bool, write_bool, NativeLayout};
use super::plan::{Arg, Plan, RefKind, Ret};
use super::strings::{self, Enc};
use super::CURRENT;
use crate::corelib::mem;
use crate::objects::{obj_of, store};
use crate::runtime::{RtExc, Runtime};
use crate::types::Store;
use crate::value::{Value, W};

type R<T> = Result<T, Value>;

/// A bound native function: its address, plan and forward thunk.
pub(crate) struct Stub {
    pub target: u64,
    pub plan: Rc<Plan>,
    pub thunk: Rc<Thunk>,
    pub set_last_error: bool,
}

/// What a call must copy back once the native function returns.
enum After {
    Bool { managed: usize, native: usize, width: u8 },
    AnsiChar { managed: usize, native: usize },
    Struct { layout: Rc<NativeLayout>, managed: usize, native: usize },
    Str { managed: Option<usize>, native: usize, enc: Enc },
}

/// The argument words of one call and the memory they point to.
#[derive(Default)]
struct Frame {
    slots: Vec<u64>,
    buffers: Vec<Box<[u64]>>,
    allocs: mem::TaskBlocks,
    after: Vec<After>,
}

impl Drop for Frame {
    fn drop(&mut self) {
        // An in/out callee may have freed and replaced individual strings.
        // Release the contents of the final slots while the argument buffers
        // are still alive, even on an exception or failed conversion.
        for after in &self.after {
            match after {
                After::Str { native, .. } => {
                    // SAFETY: this is a pointer-sized, zero-initialized buffer.
                    mem::task::free(unsafe { mem::read::<usize>(*native) });
                }
                After::Struct { native, layout, .. } => layout.destroy(*native),
                _ => {}
            }
        }
    }
}

impl Frame {
    fn structure(&mut self, rt: &mut Runtime, layout: &Rc<NativeLayout>, m: usize, input: bool, output: bool) -> R<u64> {
        let n = self.buffer(layout.size);
        if output {
            if input {
                layout.transfer_native(rt, m, n)?;
            }
            self.after.push(After::Struct { layout: layout.clone(), managed: m, native: n });
        } else if input {
            layout.to_native(rt, m, n, &mut self.allocs)?;
        }
        Ok(n as u64)
    }

    /// `size` zeroed bytes that live until the call ends.
    fn buffer(&mut self, size: u32) -> usize {
        let b = vec![0u64; (size as usize).div_ceil(8).max(1)].into_boxed_slice();
        let p = b.as_ptr() as usize;
        self.buffers.push(b);
        p
    }
}

/// The word of a pointer-like stack value.
pub(crate) fn word(v: &Value) -> u64 {
    match v {
        Value::Ptr(p) => *p as u64,
        v => v.as_integer().unwrap_or(0) as u64,
    }
}

fn truthy(v: &Value) -> bool {
    v.as_integer().is_some_and(|x| x != 0)
}

/// An integer stack value as the bits of a C integer of `size` bytes, extended to 32 bits.
pub(crate) fn int_bits(v: &Value, size: u8, signed: bool) -> u64 {
    let x = v.as_integer().unwrap_or(0);
    match (size, signed) {
        (1, true) => x as i8 as i32 as u32 as u64,
        (1, false) => x as u8 as u64,
        (2, true) => x as i16 as i32 as u32 as u64,
        (2, false) => x as u16 as u64,
        (4, _) => x as u32 as u64,
        _ => x as u64,
    }
}

/// The stack value of C integer bits of `size` bytes.
pub(crate) fn int_value(bits: u64, size: u8, signed: bool) -> Value {
    match (size, signed) {
        (1, true) => Value::i4(bits as i8 as i32),
        (1, false) => Value::i4(bits as u8 as i32),
        (2, true) => Value::i4(bits as i16 as i32),
        (2, false) => Value::i4(bits as u16 as i32),
        (4, _) => Value::i4(bits as u32 as i32),
        _ => Value::I8(bits as i64),
    }
}

pub(crate) fn bool_bits(b: bool, width: u8) -> u64 {
    match (b, width) {
        (false, _) => 0,
        (true, 2) => 0xffff,
        (true, _) => 1,
    }
}

pub(crate) fn bool_of_bits(bits: u64, width: u8) -> bool {
    match width {
        1 => bits as u8 != 0,
        2 => bits as u16 != 0,
        _ => bits as u32 != 0,
    }
}

/// The bytes of `piece` of the native value at `at`, zero-padded to a word.
///
/// # Safety
/// `at + piece.offset` has `piece.size` readable bytes.
pub(crate) unsafe fn read_piece(at: usize, piece: &Piece) -> u64 {
    let mut w = [0u8; 8];
    w[..piece.size as usize].copy_from_slice(mem::bytes(at + piece.offset as usize, piece.size as usize));
    u64::from_le_bytes(w)
}

/// Store the bytes of `piece` from the word `bits` into the native value at `at`.
///
/// # Safety
/// `at + piece.offset` has `piece.size` writable bytes.
pub(crate) unsafe fn write_piece(at: usize, piece: &Piece, bits: u64) {
    let b = bits.to_le_bytes();
    std::ptr::copy_nonoverlapping(b.as_ptr(), (at + piece.offset as usize) as *mut u8, piece.size as usize);
}

fn array_data(v: &Value) -> u64 {
    obj_of(v).map_or(0, |o| o.body() as u64)
}

/// A `SafeHandle`'s `handle` word.
fn safe_handle_word(rt: &mut Runtime, v: &Value) -> R<u64> {
    if v.is_null() {
        return Err(crate::bind::throw(rt, "System.ArgumentNullException", "Value cannot be null. (Parameter 'SafeHandle')"));
    }
    let aux = super::safe_handle_field(rt)?;
    let Value::Obj(g) = v else { return rt.null_ref() };
    Ok(word(&crate::objects::read_field(g, aux)))
}

fn string_arg(rt: &mut Runtime, v: &Value, enc: Enc, f: &mut Frame) -> R<u64> {
    if enc == Enc::Utf16 {
        if let Some(o) = obj_of(v).filter(|_| crate::objects::chars_of(v).is_some()) {
            return Ok(o.body() as u64);
        }
    }
    let Some(units) = strings::chars(v) else { return Ok(0) };
    Ok(strings::alloc_c_string(rt, &mut f.allocs, &units, enc)? as u64)
}

fn marshal(rt: &mut Runtime, a: &Arg, v: &Value, f: &mut Frame) -> R<()> {
    let slot = match a {
        Arg::Int { size, signed } => int_bits(v, *size, *signed),
        Arg::F32 => (v.as_float().unwrap_or(0.0) as f32).to_bits() as u64,
        Arg::F64 => v.as_float().unwrap_or(0.0).to_bits(),
        Arg::Word { .. } => word(v),
        Arg::Bool(w) => bool_bits(truthy(v), *w),
        Arg::AnsiChar => strings::ansi_byte(v.as_integer().unwrap_or(0) as u16) as u64,
        Arg::Str(enc) => string_arg(rt, v, *enc, f)?,
        Arg::Array { .. } => array_data(v),
        Arg::Struct { layout, pass } => {
            let m = word(v) as usize;
            if m == 0 {
                return rt.null_ref();
            }
            let native = if layout.blittable {
                m
            } else {
                let n = f.buffer(layout.size);
                layout.to_native(rt, m, n, &mut f.allocs)?;
                n
            };
            match pass {
                AggArg::Regs(pieces) => {
                    for p in pieces {
                        // SAFETY: `native` holds the struct's `size` bytes; pieces lie inside.
                        f.slots.push(unsafe { read_piece(native, p) });
                    }
                    return Ok(());
                }
                AggArg::ByRef => {
                    let copy = f.buffer(layout.size);
                    // SAFETY: both hold `size` bytes.
                    unsafe { mem::copy(copy, native, layout.size as usize) };
                    copy as u64
                }
            }
        }
        Arg::Ref { kind, copy_in, copy_out } => {
            let m = word(v) as usize;
            match kind {
                RefKind::Direct => m as u64,
                _ if m == 0 => 0,
                RefKind::Bool(w) => {
                    let n = f.buffer(8);
                    // SAFETY: `m` is the address of a managed bool, `n` an 8-byte buffer.
                    unsafe {
                        if *copy_in {
                            write_bool(n, *w, mem::read::<u8>(m) != 0);
                        }
                    }
                    if *copy_out {
                        f.after.push(After::Bool { managed: m, native: n, width: *w });
                    }
                    n as u64
                }
                RefKind::AnsiChar => {
                    let n = f.buffer(8);
                    if *copy_in {
                        // SAFETY: `m` is the address of a managed char.
                        unsafe { mem::write::<u8>(n, strings::ansi_byte(mem::read::<u16>(m))) };
                    }
                    if *copy_out {
                        f.after.push(After::AnsiChar { managed: m, native: n });
                    }
                    n as u64
                }
                RefKind::Struct(layout) => f.structure(rt, layout, m, *copy_in, *copy_out)?,
                RefKind::Str(enc) => {
                    let n = f.buffer(8);
                    if *copy_in {
                        // SAFETY: this is a managed string reference slot.
                        let s = unsafe { mem::load(m, Store::Ref) };
                        let p = strings::task_string(rt, &s, *enc)?;
                        // SAFETY: n is the native pointer slot for this argument.
                        unsafe { mem::write(n, p) };
                    }
                    f.after.push(After::Str { managed: copy_out.then_some(m), native: n, enc: *enc });
                    n as u64
                }
            }
        }
        Arg::Delegate if v.is_null() => 0,
        Arg::Delegate => super::callback::delegate_pointer(rt, v)?,
        Arg::SafeHandle => safe_handle_word(rt, v)?,
        Arg::FormattedClass { layout, copy_in, copy_out } => match obj_of(v) {
            None => 0,
            Some(o) => {
                let body = o.body() as usize;
                if layout.blittable {
                    body as u64
                } else {
                    f.structure(rt, layout, body, *copy_in, *copy_out)?
                }
            }
        },
    };
    f.slots.push(slot);
    Ok(())
}

fn copy_back(rt: &mut Runtime, after: &[After]) -> R<()> {
    for a in after {
        // SAFETY: each entry pairs a live managed location with the buffer the callee filled.
        unsafe {
            match a {
                After::Bool { managed, native, width } => mem::write::<u8>(*managed, read_bool(*native, *width) as u8),
                After::AnsiChar { managed, native } => mem::write::<u16>(*managed, mem::read::<u8>(*native) as u16),
                After::Struct { layout, managed, native } => layout.to_managed(rt, *native, *managed)?,
                After::Str { managed: None, .. } => {}
                After::Str { managed: Some(managed), native, enc } => {
                    let s = strings::from_c_string(rt, mem::read::<usize>(*native), *enc)?;
                    store(*managed as *mut u8, Store::Ref, &s);
                }
            }
        }
    }
    Ok(())
}

/// The managed struct for the native value at `native`, in the runtime's return buffer (what a
/// call returning a struct hands its caller).
pub(crate) fn struct_result(rt: &mut Runtime, layout: &NativeLayout, native: usize) -> R<Value> {
    let m = rt.vt.zeroed_result(layout.managed_size as usize);
    layout.to_managed(rt, native, m)?;
    Ok(Value::Ptr(m))
}

fn unmarshal(rt: &mut Runtime, ret: &Ret, bits: u64, hidden: Option<usize>, after: &[After]) -> R<Value> {
    // A native result already belongs to this call. Free it even if
    // converting a different output failed before we reached the result.
    let copied = copy_back(rt, after);
    match ret {
        Ret::Str(enc) => {
            let result = copied.and_then(|_| strings::from_c_string(rt, bits as usize, *enc));
            mem::task::free(bits as usize);
            result
        }
        Ret::Struct { layout, pass } => {
            let mut word = 0u64;
            let native = match (pass, hidden) {
                (AggRet::Hidden, Some(p)) => p,
                (AggRet::Reg(piece), _) => {
                    let at = &mut word as *mut u64 as usize;
                    // SAFETY: a register result has at most one word.
                    unsafe { write_piece(at, piece, bits) };
                    at
                }
                (AggRet::Hidden, None) => return Err(rt.exc(RtExc::Internal("a struct result without its buffer".into()))),
            };
            let result = copied.and_then(|_| struct_result(rt, layout, native));
            if !layout.blittable {
                layout.destroy(native);
            }
            result
        }
        scalar => {
            copied?;
            Ok(match scalar {
                Ret::Void => Value::Null,
                Ret::Int { size, signed } => int_value(bits, *size, *signed),
                Ret::F32 => Value::R4(W(f32::from_bits(bits as u32))),
                Ret::F64 => Value::R8(f64::from_bits(bits)),
                Ret::Word { ptr: true } => Value::Ptr(bits as usize),
                Ret::Word { ptr: false } => Value::NInt(bits as i64),
                Ret::Bool(w) => Value::bool(bool_of_bits(bits, *w)),
                Ret::AnsiChar => Value::i4(bits as u8 as i32),
                Ret::SafeHandle(t) => super::new_safe_handle(rt, *t, bits)?,
                Ret::Delegate(_) if bits == 0 => Value::Null,
                Ret::Delegate(t) => super::callback::delegate_for_pointer(rt, bits, *t)?,
                Ret::Str(_) | Ret::Struct { .. } => unreachable!(),
            })
        }
    }
}

/// Call `target` through `thunk` with `slots`, keeping the system error in step with the one
/// CoreLib sees (`Marshal.GetLastSystemError`) and recording it for `SetLastError` imports.
pub(crate) fn raw_call(rt: &mut Runtime, target: u64, thunk: &Thunk, slots: &[u64], set_last_error: bool) -> R<u64> {
    use crate::corelib::natives;
    let before = if set_last_error { 0 } else { natives::emulated_system_error() };
    lumen_os::errno::set_last_system_error(before);
    let mut ret = 0u64;
    let rt_ptr: *mut Runtime = rt;
    let prev = CURRENT.with(|c| c.replace(rt_ptr));
    // SAFETY: `thunk` was built for the lowered signature `slots` follows, and `target` is a
    // native function of that signature. Callbacks reach the runtime through `CURRENT` while
    // the native code runs; `rt` is not used until it returns.
    unsafe { thunk.as_call()(target, slots.as_ptr(), &mut ret) };
    CURRENT.with(|c| c.set(prev));
    let err = lumen_os::errno::last_system_error();
    natives::set_emulated_system_error(err);
    if set_last_error {
        natives::store_last_pinvoke_error(err);
    }
    if let Some(e) = rt.pinv.pending.take() {
        return Err(e);
    }
    Ok(ret)
}

/// Call the native function of `stub` with the managed arguments `args`.
pub(crate) fn invoke(rt: &mut Runtime, stub: &Stub, args: &[Value]) -> R<Value> {
    let plan = &stub.plan;
    if args.len() != plan.params.len() {
        return rt.bad_program(format!("a native call with {} arguments for {} parameters", args.len(), plan.params.len()));
    }
    let mut f = Frame::default();
    f.slots.reserve(plan.sig.params.len());
    let hidden = match &plan.ret {
        Ret::Struct { layout, pass: AggRet::Hidden } => {
            let p = f.buffer(layout.size);
            f.slots.push(p as u64);
            Some(p)
        }
        _ => None,
    };
    for (a, v) in plan.params.iter().zip(args) {
        marshal(rt, a, v, &mut f)?;
    }
    let bits = raw_call(rt, stub.target, &stub.thunk, &f.slots, stub.set_last_error)?;
    unmarshal(rt, &plan.ret, bits, hidden, &f.after)
}
