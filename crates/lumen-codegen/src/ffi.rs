//! Calls between Rust and C functions whose signatures are only known at run time, through small
//! thunks compiled for the host C calling convention.
//!
//! - [`call_thunk`]: a forward thunk for one lowered signature. Rust calls it as
//!   [`CallThunk`] `(target, args, ret)`: it loads each argument from the 8-byte slot `args[i]`
//!   (as its declared type, from the low bytes), calls `target` and stores the result at `ret`.
//! - [`callback_thunk`]: a C function of a lowered signature that forwards its arguments, each
//!   widened to the raw bits of a `u64` (only the low bits of a narrower type are meaningful), to a
//!   [`Dispatcher`] along with a context word baked into the code, and returns the dispatcher's
//!   result narrowed to the declared result type.
//! - [`classify_arg`] / [`classify_ret`]: how the host ABI passes a struct by value, as scalar
//!   register pieces, a pointer to a copy, or a hidden result pointer.
//!
//! Signatures here are lowered: every parameter is `I32`, `I64`, `F32` or `F64`, with at most one
//! result. Language front ends (C# P/Invoke, bun:ffi) map their types onto them. Thunks need a
//! native backend (x86-64 or AArch64); other targets get an error.

use crate::builder::FunctionBuilder;
use crate::ir::{ConvOp, Function, MemKind, Signature, Type, Value};

/// The forward thunk's entry: `target` is the C function, `args` one 8-byte slot per lowered
/// parameter, `ret` an 8-byte slot for the result (left untouched without one).
pub type CallThunk = unsafe extern "C" fn(target: u64, args: *const u64, ret: *mut u64);

/// Most lowered parameters a callback can take.
pub const MAX_CALLBACK_ARGS: usize = 16;

/// What a callback thunk calls: the context word, then one word per parameter (unused ones 0).
pub type Dispatcher = unsafe extern "C" fn(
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
) -> u64;

/// Generated code; dropping it frees the code.
pub struct Thunk {
    entry: u64,
    _mem: crate::jitmem::ExecMemory,
}

impl Thunk {
    /// The address of the thunk's code.
    pub fn entry(&self) -> u64 {
        self.entry
    }

    /// The forward thunk as a callable function (only for thunks from [`call_thunk`]).
    pub fn as_call(&self) -> CallThunk {
        // SAFETY: `entry` is the code of a function with the `CallThunk` signature.
        unsafe { std::mem::transmute::<usize, CallThunk>(self.entry as usize) }
    }
}

/// Whether this target can generate thunks.
pub fn supported() -> bool {
    cfg!(any(target_arch = "x86_64", all(target_arch = "aarch64", not(target_os = "ios"))))
}

/// Calling conventions the struct classification knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CAbi {
    /// Windows x64.
    Win64,
    /// System V AMD64 (Linux, macOS and the BSDs on x86-64).
    SysV64,
    /// AAPCS64 (and Apple's arm64 variant, which passes structs the same way).
    Aapcs64,
    /// Anything else (32-bit hosts, wasm).
    Other,
}

/// The C calling convention of this host.
pub fn host_abi() -> CAbi {
    if cfg!(all(target_arch = "x86_64", windows)) {
        CAbi::Win64
    } else if cfg!(target_arch = "x86_64") {
        CAbi::SysV64
    } else if cfg!(target_arch = "aarch64") {
        CAbi::Aapcs64
    } else {
        CAbi::Other
    }
}

/// The class of a scalar leaf of a struct.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldClass {
    Int,
    F32,
    F64,
}

/// A struct as the ABI sees it: its size and its scalar leaves (nested structs and fixed arrays
/// flattened) as `(offset, size, class)`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Aggregate {
    pub size: u32,
    pub fields: Vec<(u32, u32, FieldClass)>,
}

/// A register-sized part of a struct: `size` bytes at `offset`, zero-padded and passed as `ty`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    pub ty: Type,
    pub offset: u32,
    pub size: u32,
}

/// How a struct argument is passed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AggArg {
    /// As these scalar arguments, in order.
    Regs(Vec<Piece>),
    /// As a pointer to a copy the caller owns.
    ByRef,
}

/// How a struct result comes back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AggRet {
    /// In the result register, as this piece.
    Reg(Piece),
    /// Through a pointer the caller passes as an extra first argument (the callee returns it).
    Hidden,
}

/// The pieces of `agg` per 8-byte unit, `F64` where every leaf in the unit is a float, else `I64`.
fn eightbytes(agg: &Aggregate) -> Vec<Piece> {
    let n = agg.size.div_ceil(8);
    (0..n)
        .map(|k| {
            let (lo, hi) = (k * 8, (k * 8 + 8).min(agg.size));
            let leaves: Vec<_> = agg.fields.iter().filter(|(off, size, _)| *off < hi && off + size > lo).collect();
            let float = !leaves.is_empty() && leaves.iter().all(|(_, _, c)| *c != FieldClass::Int);
            Piece { ty: if float { Type::F64 } else { Type::I64 }, offset: lo, size: hi - lo }
        })
        .collect()
}

/// The members of a homogeneous floating-point aggregate (1 to 4 floats of one width), if `agg`
/// is one.
fn hfa(agg: &Aggregate) -> Option<Vec<Piece>> {
    let first = agg.fields.first()?.2;
    if first == FieldClass::Int || agg.fields.len() > 4 || agg.fields.iter().any(|f| f.2 != first) {
        return None;
    }
    let (ty, width) = if first == FieldClass::F32 { (Type::F32, 4) } else { (Type::F64, 8) };
    if agg.size != width * agg.fields.len() as u32 {
        return None;
    }
    Some(agg.fields.iter().map(|&(offset, _, _)| Piece { ty, offset, size: width }).collect())
}

/// How `abi` passes `agg` by value as an argument.
pub fn classify_arg(abi: CAbi, agg: &Aggregate) -> Result<AggArg, String> {
    match abi {
        CAbi::Win64 => Ok(match agg.size {
            1 | 2 | 4 | 8 => AggArg::Regs(vec![Piece { ty: Type::I64, offset: 0, size: agg.size }]),
            _ => AggArg::ByRef,
        }),
        CAbi::SysV64 if agg.size == 0 => Ok(AggArg::Regs(Vec::new())),
        CAbi::SysV64 if agg.size <= 16 => Ok(AggArg::Regs(eightbytes(agg))),
        CAbi::SysV64 => Err(format!("a struct of {} bytes passed by value in memory is not supported", agg.size)),
        CAbi::Aapcs64 => {
            if let Some(members) = hfa(agg) {
                return Ok(AggArg::Regs(members));
            }
            Ok(match agg.size {
                0 => AggArg::Regs(Vec::new()),
                1..=16 => AggArg::Regs(eightbytes(agg).into_iter().map(|p| Piece { ty: Type::I64, ..p }).collect()),
                _ => AggArg::ByRef,
            })
        }
        CAbi::Other => Err("structs by value are not supported on this target".into()),
    }
}

/// How `abi` returns `agg` by value.
pub fn classify_ret(abi: CAbi, agg: &Aggregate) -> Result<AggRet, String> {
    let two_regs = || Err(format!("a struct result of {} bytes in two registers is not supported", agg.size));
    match abi {
        CAbi::Win64 => Ok(match agg.size {
            1 | 2 | 4 | 8 => AggRet::Reg(Piece { ty: Type::I64, offset: 0, size: agg.size }),
            _ => AggRet::Hidden,
        }),
        CAbi::SysV64 => match agg.size {
            1..=8 => Ok(AggRet::Reg(eightbytes(agg)[0])),
            9..=16 => two_regs(),
            _ => Ok(AggRet::Hidden),
        },
        CAbi::Aapcs64 => {
            if let Some(members) = hfa(agg) {
                return if members.len() == 1 { Ok(AggRet::Reg(members[0])) } else { two_regs() };
            }
            match agg.size {
                1..=8 => Ok(AggRet::Reg(Piece { ty: Type::I64, offset: 0, size: agg.size })),
                9..=16 => two_regs(),
                _ => Err(format!("a struct result of {} bytes returned through x8 is not supported", agg.size)),
            }
        }
        CAbi::Other => Err("structs by value are not supported on this target".into()),
    }
}

fn mem_kind(ty: Type) -> Result<MemKind, String> {
    Ok(match ty {
        Type::I32 => MemKind::I32,
        Type::I64 => MemKind::I64,
        Type::F32 => MemKind::F32,
        Type::F64 => MemKind::F64,
        Type::V128 => return Err("vector arguments are not supported in native calls".into()),
    })
}

fn check(sig: &Signature) -> Result<(), String> {
    if sig.results.len() > 1 {
        return Err("native calls return at most one value".into());
    }
    for &t in sig.params.iter().chain(&sig.results) {
        mem_kind(t)?;
    }
    Ok(())
}

/// A forward thunk for C functions of signature `sig` (see [`CallThunk`]).
pub fn call_thunk(sig: &Signature) -> Result<Thunk, String> {
    check(sig)?;
    let mut func = Function::new("ffi_call", Signature::new(vec![Type::I64; 3], Vec::new()));
    let callee_sig = func.import_signature(sig.clone());
    let mut b = FunctionBuilder::new(&mut func);
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (target, argv, retp) = (p[0], p[1], p[2]);
    let mut args = Vec::with_capacity(sig.params.len());
    for (i, &t) in sig.params.iter().enumerate() {
        args.push(b.load(mem_kind(t)?, argv, (i * 8) as i32));
    }
    let results = b.call_indirect(callee_sig, target, &args);
    if let (Some(&r), Some(&t)) = (results.first(), sig.results.first()) {
        b.store(mem_kind(t)?, retp, r, 0);
    }
    b.ret(&[]);
    b.finish();
    build(func)
}

fn widen(b: &mut FunctionBuilder, v: Value, ty: Type) -> Value {
    match ty {
        Type::I32 => b.convert(ConvOp::Uext, Type::I64, v),
        Type::F32 => {
            let bits = b.convert(ConvOp::Bitcast, Type::I32, v);
            b.convert(ConvOp::Uext, Type::I64, bits)
        }
        Type::F64 => b.convert(ConvOp::Bitcast, Type::I64, v),
        Type::I64 | Type::V128 => v,
    }
}

fn narrow(b: &mut FunctionBuilder, v: Value, ty: Type) -> Value {
    match ty {
        Type::I32 => b.convert(ConvOp::Wrap, Type::I32, v),
        Type::F32 => {
            let bits = b.convert(ConvOp::Wrap, Type::I32, v);
            b.convert(ConvOp::Bitcast, Type::F32, bits)
        }
        Type::F64 => b.convert(ConvOp::Bitcast, Type::F64, v),
        Type::I64 | Type::V128 => v,
    }
}

/// A C function of signature `sig` that calls `dispatch(ctx, args...)` (see [`Dispatcher`]).
pub fn callback_thunk(sig: &Signature, ctx: u64, dispatch: Dispatcher) -> Result<Thunk, String> {
    check(sig)?;
    if sig.params.len() > MAX_CALLBACK_ARGS {
        return Err(format!("callbacks take at most {MAX_CALLBACK_ARGS} native arguments"));
    }
    let mut func = Function::new("ffi_callback", sig.clone());
    let dispatch_sig = func.import_signature(Signature::new(vec![Type::I64; MAX_CALLBACK_ARGS + 1], vec![Type::I64]));
    let mut b = FunctionBuilder::new(&mut func);
    let entry = b.create_entry_block();
    let params = b.block_params(entry).to_vec();
    let mut args = Vec::with_capacity(MAX_CALLBACK_ARGS + 1);
    args.push(b.iconst(Type::I64, ctx as i64));
    for (&v, &t) in params.iter().zip(&sig.params) {
        args.push(widen(&mut b, v, t));
    }
    while args.len() < MAX_CALLBACK_ARGS + 1 {
        args.push(b.iconst(Type::I64, 0));
    }
    let callee = b.iconst(Type::I64, dispatch as usize as i64);
    let r = b.call_indirect(dispatch_sig, callee, &args)[0];
    match sig.results.first() {
        Some(&t) => {
            let v = narrow(&mut b, r, t);
            b.ret(&[v]);
        }
        None => b.ret(&[]),
    }
    b.finish();
    build(func)
}

fn build(func: Function) -> Result<Thunk, String> {
    crate::verify::verify(&func)?;
    load_native(func)
}

#[cfg(target_arch = "x86_64")]
fn load_native(func: Function) -> Result<Thunk, String> {
    let compiled = crate::x64::compile_owned(func, &crate::x64::Config::host(None))?;
    let (mem, addrs) = crate::x64::load(&[compiled], |_, _| None)?;
    Ok(Thunk { entry: addrs[0], _mem: mem })
}

#[cfg(all(target_arch = "aarch64", not(target_os = "ios")))]
fn load_native(func: Function) -> Result<Thunk, String> {
    let compiled = crate::aarch64::compile_owned(func, &crate::aarch64::Config::host(None))?;
    let (mem, addrs) = crate::aarch64::load(&[compiled], |_, _| None)?;
    Ok(Thunk { entry: addrs[0], _mem: mem })
}

#[cfg(not(any(target_arch = "x86_64", all(target_arch = "aarch64", not(target_os = "ios")))))]
fn load_native(_func: Function) -> Result<Thunk, String> {
    Err("native calls are not supported on this target".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agg(size: u32, fields: &[(u32, u32, FieldClass)]) -> Aggregate {
        Aggregate { size, fields: fields.to_vec() }
    }

    #[test]
    fn win64_structs() {
        let two_floats = agg(8, &[(0, 4, FieldClass::F32), (4, 4, FieldClass::F32)]);
        assert_eq!(classify_arg(CAbi::Win64, &two_floats), Ok(AggArg::Regs(vec![Piece { ty: Type::I64, offset: 0, size: 8 }])));
        let three = agg(12, &[(0, 4, FieldClass::F32), (4, 4, FieldClass::F32), (8, 4, FieldClass::F32)]);
        assert_eq!(classify_arg(CAbi::Win64, &three), Ok(AggArg::ByRef));
        assert_eq!(classify_ret(CAbi::Win64, &three), Ok(AggRet::Hidden));
        assert_eq!(classify_ret(CAbi::Win64, &agg(4, &[(0, 4, FieldClass::Int)])), Ok(AggRet::Reg(Piece { ty: Type::I64, offset: 0, size: 4 })));
    }

    #[test]
    fn sysv_structs() {
        let mixed = agg(16, &[(0, 8, FieldClass::F64), (8, 4, FieldClass::Int), (12, 4, FieldClass::F32)]);
        assert_eq!(
            classify_arg(CAbi::SysV64, &mixed),
            Ok(AggArg::Regs(vec![Piece { ty: Type::F64, offset: 0, size: 8 }, Piece { ty: Type::I64, offset: 8, size: 8 }]))
        );
        let two_floats = agg(8, &[(0, 4, FieldClass::F32), (4, 4, FieldClass::F32)]);
        assert_eq!(classify_ret(CAbi::SysV64, &two_floats), Ok(AggRet::Reg(Piece { ty: Type::F64, offset: 0, size: 8 })));
        assert!(classify_ret(CAbi::SysV64, &mixed).is_err());
        assert_eq!(classify_ret(CAbi::SysV64, &agg(24, &[(0, 8, FieldClass::Int); 1])), Ok(AggRet::Hidden));
        assert!(classify_arg(CAbi::SysV64, &agg(24, &[(0, 8, FieldClass::Int)])).is_err());
    }

    #[test]
    fn aapcs64_structs() {
        let three = agg(12, &[(0, 4, FieldClass::F32), (4, 4, FieldClass::F32), (8, 4, FieldClass::F32)]);
        assert_eq!(
            classify_arg(CAbi::Aapcs64, &three),
            Ok(AggArg::Regs(vec![
                Piece { ty: Type::F32, offset: 0, size: 4 },
                Piece { ty: Type::F32, offset: 4, size: 4 },
                Piece { ty: Type::F32, offset: 8, size: 4 },
            ]))
        );
        let ints = agg(12, &[(0, 4, FieldClass::Int), (4, 4, FieldClass::Int), (8, 4, FieldClass::Int)]);
        assert_eq!(
            classify_arg(CAbi::Aapcs64, &ints),
            Ok(AggArg::Regs(vec![Piece { ty: Type::I64, offset: 0, size: 8 }, Piece { ty: Type::I64, offset: 8, size: 4 }]))
        );
        assert_eq!(classify_arg(CAbi::Aapcs64, &agg(32, &[(0, 8, FieldClass::Int)])), Ok(AggArg::ByRef));
    }

    extern "C" fn add3(a: i64, b: i32, c: i64) -> i64 {
        a + b as i64 + c
    }

    extern "C" fn mix(a: i32, b: f64, c: f32, d: i64, e: i32, f: f64, g: i32, h: i64, i: f32, j: i32) -> f64 {
        a as f64 + b + c as f64 + d as f64 + e as f64 + f + g as f64 + h as f64 + i as f64 + j as f64
    }

    extern "C" fn half(x: f32) -> f32 {
        x / 2.0
    }

    fn call(sig: Signature, target: usize, args: &[u64]) -> u64 {
        let thunk = call_thunk(&sig).expect("thunk");
        let mut ret = 0u64;
        // SAFETY: `target` has signature `sig` and `args` holds one slot per parameter.
        unsafe { thunk.as_call()(target as u64, args.as_ptr(), &mut ret) };
        ret
    }

    #[test]
    fn forward_calls() {
        if !supported() {
            return;
        }
        let r = call(Signature::new(vec![Type::I64, Type::I32, Type::I64], vec![Type::I64]), add3 as usize, &[40, (-3i32) as u32 as u64, 5]);
        assert_eq!(r as i64, 42);
        let (f, d) = (Type::F64, Type::I64);
        let sig = Signature::new(vec![Type::I32, f, Type::F32, d, Type::I32, f, Type::I32, d, Type::F32, Type::I32], vec![f]);
        let args = [1, 2.5f64.to_bits(), 3.0f32.to_bits() as u64, 4, 5, 6.5f64.to_bits(), 7, 8, 9.0f32.to_bits() as u64, 10];
        assert_eq!(f64::from_bits(call(sig, mix as usize, &args)), 56.0);
        let r = call(Signature::new(vec![Type::F32], vec![Type::F32]), half as usize, &[5.0f32.to_bits() as u64]);
        assert_eq!(f32::from_bits(r as u32), 2.5);
    }

    unsafe extern "C" fn dispatch(
        ctx: u64,
        a0: u64,
        a1: u64,
        a2: u64,
        _: u64,
        _: u64,
        _: u64,
        _: u64,
        _: u64,
        _: u64,
        _: u64,
        _: u64,
        _: u64,
        _: u64,
        _: u64,
        _: u64,
        _: u64,
    ) -> u64 {
        let x = a0 as u32 as i32 as f64 + f64::from_bits(a1) + f32::from_bits(a2 as u32) as f64;
        (x * ctx as f64).to_bits()
    }

    #[test]
    fn callbacks() {
        if !supported() {
            return;
        }
        let sig = Signature::new(vec![Type::I32, Type::F64, Type::F32], vec![Type::F64]);
        let thunk = callback_thunk(&sig, 3, dispatch).expect("thunk");
        // SAFETY: the thunk has the C signature `sig`.
        let f: extern "C" fn(i32, f64, f32) -> f64 = unsafe { std::mem::transmute(thunk.entry() as usize) };
        assert_eq!(f(-2, 1.5, 0.25), -0.75);
        let r = call(sig, thunk.entry() as usize, &[7, 1.0f64.to_bits(), 2.0f32.to_bits() as u64]);
        assert_eq!(f64::from_bits(r), 30.0);
    }
}
