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
    Str { managed: usize, native: usize, enc: Enc },
}

/// The argument words of one call and the memory they point to.
#[derive(Default)]
struct Frame {
    slots: Vec<u64>,
    buffers: Vec<Box<[u64]>>,
    allocs: Vec<usize>,
    after: Vec<After>,
}

impl Drop for Frame {
    fn drop(&mut self) {
        for &p in &self.allocs {
            mem::free(p);
        }
    }
}

impl Frame {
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

fn string_arg(v: &Value, enc: Enc, f: &mut Frame) -> u64 {
    if enc == Enc::Utf16 {
        if let Some(o) = obj_of(v).filter(|_| crate::objects::chars_of(v).is_some()) {
            return o.body() as u64;
        }
    }
    match strings::chars(v) {
        Some(units) => {
            let p = strings::alloc_c_string(&units, enc);
            f.allocs.push(p);
            p as u64
        }
        None => 0,
    }
}

fn marshal(rt: &mut Runtime, a: &Arg, v: &Value, f: &mut Frame) -> R<()> {
    let slot = match a {
        Arg::Int { size, signed } => int_bits(v, *size, *signed),
        Arg::F32 => (v.as_float().unwrap_or(0.0) as f32).to_bits() as u64,
        Arg::F64 => v.as_float().unwrap_or(0.0).to_bits(),
        Arg::Word { .. } => word(v),
        Arg::Bool(w) => bool_bits(truthy(v), *w),
        Arg::AnsiChar => strings::ansi_byte(v.as_integer().unwrap_or(0) as u16) as u64,
        Arg::Str(enc) => string_arg(v, *enc, f),
        Arg::Array => array_data(v),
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
                RefKind::Struct(layout) => {
                    let n = f.buffer(layout.size);
                    if *copy_in {
                        layout.to_native(rt, m, n, &mut f.allocs)?;
                    }
                    if *copy_out {
                        f.after.push(After::Struct { layout: layout.clone(), managed: m, native: n });
                    }
                    n as u64
                }
                RefKind::Str(enc) => {
                    let n = f.buffer(8);
                    if *copy_in {
                        // SAFETY: `m` is the address of a managed string reference.
                        let s = unsafe { crate::objects::load(m as *const u8, Store::Ref) };
                        if let Some(units) = strings::chars(&s) {
                            let p = strings::alloc_c_string(&units, *enc);
                            f.allocs.push(p);
                            // SAFETY: `n` is an 8-byte buffer.
                            unsafe { mem::write::<usize>(n, p) };
                        }
                    }
                    if *copy_out {
                        f.after.push(After::Str { managed: m, native: n, enc: *enc });
                    }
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
                    let n = f.buffer(layout.size);
                    if *copy_in {
                        layout.to_native(rt, body, n, &mut f.allocs)?;
                    }
                    if *copy_out {
                        f.after.push(After::Struct { layout: layout.clone(), managed: body, native: n });
                    }
                    n as u64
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
                After::Str { managed, native, enc } => {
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
    let words = (layout.managed_size as usize).div_ceil(8).max(1);
    rt.vt.retbuf.clear();
    rt.vt.retbuf.resize(words, 0);
    let m = rt.vt.retbuf.as_mut_ptr() as usize;
    layout.to_managed(rt, native, m)?;
    Ok(Value::Ptr(m))
}

fn unmarshal(rt: &mut Runtime, ret: &Ret, bits: u64, hidden: Option<usize>) -> R<Value> {
    Ok(match ret {
        Ret::Void => Value::Null,
        Ret::Int { size, signed } => int_value(bits, *size, *signed),
        Ret::F32 => Value::R4(W(f32::from_bits(bits as u32))),
        Ret::F64 => Value::R8(f64::from_bits(bits)),
        Ret::Word { ptr: true } => Value::Ptr(bits as usize),
        Ret::Word { ptr: false } => Value::NInt(bits as i64),
        Ret::Bool(w) => Value::bool(bool_of_bits(bits, *w)),
        Ret::AnsiChar => Value::i4(bits as u8 as i32),
        Ret::Str(enc) => strings::from_c_string(rt, bits as usize, *enc)?,
        Ret::Struct { layout, pass } => {
            let mut tmp = vec![0u64; (layout.size as usize).div_ceil(8).max(1)];
            let native = match (pass, hidden) {
                (AggRet::Hidden, Some(p)) => p,
                (AggRet::Reg(piece), _) => {
                    let at = tmp.as_mut_ptr() as usize;
                    // SAFETY: `tmp` holds the struct's `size` bytes.
                    unsafe { write_piece(at, piece, bits) };
                    at
                }
                (AggRet::Hidden, None) => return Err(rt.exc(RtExc::Internal("a struct result without its buffer".into()))),
            };
            struct_result(rt, layout, native)?
        }
        Ret::SafeHandle(t) => super::new_safe_handle(rt, *t, bits)?,
        Ret::Delegate(_) if bits == 0 => Value::Null,
        Ret::Delegate(t) => super::callback::delegate_for_pointer(rt, bits, *t)?,
    })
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
    let after = std::mem::take(&mut f.after);
    copy_back(rt, &after)?;
    unmarshal(rt, &plan.ret, bits, hidden)
}
