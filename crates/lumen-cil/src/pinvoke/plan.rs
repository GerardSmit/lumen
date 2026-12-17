//! Marshalling plans: how each parameter and the result of a native signature cross between the
//! managed and the native side, and the lowered C signature the thunks are built for.

use std::rc::Rc;

use cildec::{TableId, Token};
use lumen_codegen::ffi::{self, AggArg, AggRet};
use lumen_codegen::{Signature, Type};

use super::layout::{bool_width, char_is_ansi, is_formatted_class, layout_of, string_enc, CharSet, NativeLayout};
use super::marshal_as::MarshalAs;
use super::strings::Enc;
use crate::generics::GenericArgs;
use crate::metadata::{AsmId, MethodSignature, SigType};
use crate::runtime::Runtime;
use crate::types::{Prim, TypeId, TypeKind};

/// Which marshalling rules apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// `[DllImport]` and delegates: strings, `bool` as `BOOL`, formatted classes and so on.
    Full,
    /// Function pointers, `[UnmanagedCallersOnly]` and `DisableRuntimeMarshalling`: blittable
    /// types only, `bool` and `char` as their bytes.
    Blittable,
}

/// A by-reference parameter.
#[derive(Clone)]
pub(crate) enum RefKind {
    /// The managed address itself (blittable target).
    Direct,
    /// A copy of a `bool` as a native boolean of this width.
    Bool(u8),
    /// A copy of a `char` as one ANSI byte.
    AnsiChar,
    /// A converted copy of a non-blittable struct.
    Struct(Rc<NativeLayout>),
    /// A `char*` slot for a string.
    Str(Enc),
}

#[derive(Clone)]
pub(crate) enum Arg {
    Int { size: u8, signed: bool },
    F32,
    F64,
    /// `nint`/`nuint` (managed `native int`) or an unmanaged pointer (`ptr`).
    Word { ptr: bool },
    Bool(u8),
    /// A `char` as one ANSI byte (a UTF-16 `char` is an `Int`).
    AnsiChar,
    Str(Enc),
    /// An array of blittable elements, passed as the address of its first element.
    Array { elem: TypeId, count: Option<u32>, index: Option<u32>, copy_in: bool, copy_out: bool },
    Struct { layout: Rc<NativeLayout>, pass: AggArg },
    Ref { kind: RefKind, copy_in: bool, copy_out: bool },
    Delegate,
    SafeHandle,
    FormattedClass { layout: Rc<NativeLayout>, copy_in: bool, copy_out: bool },
}

#[derive(Clone)]
pub(crate) enum Ret {
    Void,
    Int { size: u8, signed: bool },
    F32,
    F64,
    Word { ptr: bool },
    Bool(u8),
    AnsiChar,
    Str(Enc),
    Struct { layout: Rc<NativeLayout>, pass: AggRet },
    SafeHandle(TypeId),
    Delegate(TypeId),
}

pub(crate) struct Plan {
    pub params: Vec<Arg>,
    pub ret: Ret,
    /// The lowered C signature (a hidden result pointer included).
    pub sig: Signature,
}

/// `[In]` / `[Out]` and `MarshalAs` of one parameter (or the result).
#[derive(Clone, Default)]
pub(crate) struct ParamInfo {
    pub flags: u16,
    pub ma: Option<MarshalAs>,
}

/// The `Param` rows of method `rid` of `asm`: the result's info and one per parameter.
pub(crate) fn param_infos(rt: &Runtime, asm: AsmId, rid: u32, n: usize) -> (ParamInfo, Vec<ParamInfo>) {
    let a = rt.ts.universe.get(asm);
    let mut ret = ParamInfo::default();
    let mut params = vec![ParamInfo::default(); n];
    for (seq, flags, prid) in a.param_rows(rid) {
        let ma = if flags & 0x2000 != 0 { a.marshal_descriptor(Token::new(TableId::Param, prid)).and_then(MarshalAs::parse) } else { None };
        let info = ParamInfo { flags, ma };
        match seq as usize {
            0 => ret = info,
            k if k <= n => params[k - 1] = info,
            _ => {}
        }
    }
    (ret, params)
}

fn safe_handle_type(rt: &mut Runtime) -> Option<TypeId> {
    rt.ts.known_type("System.Runtime.InteropServices.SafeHandle").ok()
}

fn is_safe_handle(rt: &mut Runtime, t: TypeId) -> bool {
    safe_handle_type(rt).is_some_and(|sh| rt.ts.is_assignable(t, sh))
}

fn prim_arg(p: Prim, ma: Option<&MarshalAs>, charset: CharSet, mode: Mode) -> Arg {
    match p {
        Prim::Bool if mode == Mode::Full => Arg::Bool(bool_width(ma)),
        Prim::Bool | Prim::U1 => Arg::Int { size: 1, signed: false },
        Prim::Char if mode == Mode::Full && char_is_ansi(ma, charset) => Arg::AnsiChar,
        Prim::Char | Prim::U2 => Arg::Int { size: 2, signed: false },
        Prim::I1 => Arg::Int { size: 1, signed: true },
        Prim::I2 => Arg::Int { size: 2, signed: true },
        Prim::I4 => Arg::Int { size: 4, signed: true },
        Prim::U4 => Arg::Int { size: 4, signed: false },
        Prim::I8 => Arg::Int { size: 8, signed: true },
        Prim::U8 => Arg::Int { size: 8, signed: false },
        Prim::R4 => Arg::F32,
        Prim::R8 => Arg::F64,
        Prim::IntPtr | Prim::UIntPtr => Arg::Word { ptr: false },
    }
}

fn blittable_layout(rt: &mut Runtime, t: TypeId, mode: Mode) -> Result<Rc<NativeLayout>, String> {
    let l = layout_of(rt, t)?;
    if mode == Mode::Blittable && !l.blittable {
        return Err(format!("'{}' is not blittable", l.name));
    }
    Ok(l)
}

fn full_only(mode: Mode, what: &str) -> Result<(), String> {
    match mode {
        Mode::Full => Ok(()),
        Mode::Blittable => Err(format!("{what} need runtime marshalling")),
    }
}

/// The copy directions of a by-reference parameter or formatted class: `[In]`/`[Out]`, else
/// `default`.
fn directions(info: &ParamInfo, default: (bool, bool)) -> (bool, bool) {
    let (i, o) = (info.flags & 0x1 != 0, info.flags & 0x2 != 0);
    if !i && !o {
        default
    } else {
        (i, o)
    }
}

fn arg_of(rt: &mut Runtime, t: TypeId, info: &ParamInfo, charset: CharSet, mode: Mode) -> Result<Arg, String> {
    let ma = info.ma.as_ref();
    if let Some(p) = rt.ts.prim_of_type(t) {
        return Ok(prim_arg(p, ma, charset, mode));
    }
    let td = rt.ts.ty(t);
    let (kind, name, element) = (td.kind, td.name.clone(), td.element);
    match kind {
        kind if kind.is_pointer() => Ok(Arg::Word { ptr: true }),
        TypeKind::ByRef => {
            let e = element.ok_or("a by-reference type without a target")?;
            let (copy_in, copy_out) = directions(info, (true, true));
            Ok(Arg::Ref { kind: ref_kind(rt, e, ma, charset, mode)?, copy_in, copy_out })
        }
        TypeKind::Struct => {
            let layout = blittable_layout(rt, t, mode)?;
            let pass = ffi::classify_arg(ffi::host_abi(), &layout.agg)?;
            Ok(Arg::Struct { layout, pass })
        }
        TypeKind::Class if &*name == "System.String" => {
            full_only(mode, "strings")?;
            Ok(Arg::Str(string_enc(ma, charset)?))
        }
        TypeKind::SzArray => {
            let e = element.ok_or("an array type without an element type")?;
            let ok = match rt.ts.prim_of_type(e) {
                Some(Prim::Bool) => mode == Mode::Blittable || bool_width(ma) == 1,
                Some(_) => true,
                None => rt.ts.ty(e).kind == TypeKind::Struct && layout_of(rt, e)?.blittable,
            };
            if !ok {
                return Err(format!("arrays of '{}' are not blittable", rt.ts.ty(e).name));
            }
            let (copy_in, copy_out) = directions(info, (true, false));
            // Reverse marshalling needs a known native stride. Never infer
            // its byte count from a managed type with a different wire size.
            let descriptor = ma.filter(|m| m.native == super::marshal_as::ut::LPARRAY).filter(|m| {
                match (rt.ts.prim_of_type(e), m.array_subtype) {
                    (Some(Prim::Char), None) => charset != CharSet::Ansi,
                    (_, None) | (None, Some(27)) => true,
                    (Some(Prim::I1 | Prim::U1), Some(3 | 4)) => true,
                    (Some(Prim::I2 | Prim::U2 | Prim::Char), Some(5 | 6)) => true,
                    (Some(Prim::I4 | Prim::U4), Some(7 | 8)) => true,
                    (Some(Prim::I8 | Prim::U8), Some(9 | 10)) => true,
                    (Some(Prim::R4), Some(11)) | (Some(Prim::R8), Some(12)) => true,
                    _ => false,
                }
            });
            Ok(Arg::Array {
                elem: e,
                count: descriptor.and_then(|m| m.size_const),
                index: descriptor.and_then(|m| m.size_param),
                copy_in,
                copy_out,
            })
        }
        TypeKind::Delegate => {
            full_only(mode, "delegates")?;
            Ok(Arg::Delegate)
        }
        TypeKind::Class if is_safe_handle(rt, t) => {
            full_only(mode, "SafeHandles")?;
            Ok(Arg::SafeHandle)
        }
        TypeKind::Class if is_formatted_class(rt, t) => {
            full_only(mode, "classes")?;
            let layout = layout_of(rt, t)?;
            let (copy_in, copy_out) = directions(info, (true, false));
            Ok(Arg::FormattedClass { layout, copy_in, copy_out })
        }
        _ => Err(format!("parameters of type '{name}' cannot be marshaled")),
    }
}

fn ref_kind(rt: &mut Runtime, e: TypeId, ma: Option<&MarshalAs>, charset: CharSet, mode: Mode) -> Result<RefKind, String> {
    if let Some(p) = rt.ts.prim_of_type(e) {
        return Ok(match prim_arg(p, ma, charset, mode) {
            Arg::Bool(1) => RefKind::Direct,
            Arg::Bool(w) => RefKind::Bool(w),
            Arg::AnsiChar => RefKind::AnsiChar,
            _ => RefKind::Direct,
        });
    }
    let td = rt.ts.ty(e);
    let (kind, name) = (td.kind, td.name.clone());
    match kind {
        kind if kind.is_pointer() => Ok(RefKind::Direct),
        TypeKind::Struct => {
            let l = blittable_layout(rt, e, mode)?;
            Ok(if l.blittable { RefKind::Direct } else { RefKind::Struct(l) })
        }
        TypeKind::Class if &*name == "System.String" => {
            full_only(mode, "strings")?;
            Ok(RefKind::Str(string_enc(ma, charset)?))
        }
        _ => Err(format!("by-reference parameters of type '{name}' cannot be marshaled")),
    }
}

fn ret_of(rt: &mut Runtime, t: TypeId, info: &ParamInfo, charset: CharSet, mode: Mode) -> Result<Ret, String> {
    let ma = info.ma.as_ref();
    if let Some(p) = rt.ts.prim_of_type(t) {
        return Ok(match prim_arg(p, ma, charset, mode) {
            Arg::Int { size, signed } => Ret::Int { size, signed },
            Arg::F32 => Ret::F32,
            Arg::F64 => Ret::F64,
            Arg::Word { ptr } => Ret::Word { ptr },
            Arg::Bool(w) => Ret::Bool(w),
            Arg::AnsiChar => Ret::AnsiChar,
            _ => unreachable!("a primitive marshals as a scalar"),
        });
    }
    let td = rt.ts.ty(t);
    let (kind, name) = (td.kind, td.name.clone());
    match kind {
        _ if &*name == "System.Void" => Ok(Ret::Void),
        kind if kind.is_pointer() => Ok(Ret::Word { ptr: true }),
        TypeKind::Struct => {
            let layout = blittable_layout(rt, t, mode)?;
            let pass = ffi::classify_ret(ffi::host_abi(), &layout.agg)?;
            Ok(Ret::Struct { layout, pass })
        }
        TypeKind::Class if &*name == "System.String" => {
            full_only(mode, "strings")?;
            Ok(Ret::Str(string_enc(ma, charset)?))
        }
        TypeKind::Delegate => {
            full_only(mode, "delegates")?;
            Ok(Ret::Delegate(t))
        }
        TypeKind::Class if is_safe_handle(rt, t) => {
            full_only(mode, "SafeHandles")?;
            Ok(Ret::SafeHandle(t))
        }
        _ => Err(format!("results of type '{name}' cannot be marshaled")),
    }
}

fn lower_arg(a: &Arg, out: &mut Vec<Type>) {
    match a {
        Arg::Int { size: 8, .. } => out.push(Type::I64),
        Arg::Int { .. } | Arg::Bool(_) | Arg::AnsiChar => out.push(Type::I32),
        Arg::F32 => out.push(Type::F32),
        Arg::F64 => out.push(Type::F64),
        Arg::Struct { pass: AggArg::Regs(pieces), .. } => out.extend(pieces.iter().map(|p| p.ty)),
        _ => out.push(Type::I64),
    }
}

fn lower(params: &[Arg], ret: &Ret) -> Signature {
    let mut p = Vec::new();
    let results = match ret {
        Ret::Void => Vec::new(),
        Ret::Int { size: 8, .. } => vec![Type::I64],
        Ret::Int { .. } | Ret::Bool(_) | Ret::AnsiChar => vec![Type::I32],
        Ret::F32 => vec![Type::F32],
        Ret::F64 => vec![Type::F64],
        Ret::Struct { pass: AggRet::Reg(piece), .. } => vec![piece.ty],
        Ret::Struct { pass: AggRet::Hidden, .. } => {
            p.push(Type::I64);
            vec![Type::I64]
        }
        Ret::Word { .. } | Ret::Str(_) | Ret::SafeHandle(_) | Ret::Delegate(_) => vec![Type::I64],
    };
    for a in params {
        lower_arg(a, &mut p);
    }
    Signature::new(p, results)
}

/// The plan of a native signature: `sig` read from `asm` under `generic`, with the `Param` rows
/// of `rid` when the signature belongs to a method.
pub(crate) fn build(rt: &mut Runtime, asm: AsmId, sig: &MethodSignature, generic: &GenericArgs, rid: Option<u32>, charset: CharSet, mode: Mode) -> Result<Plan, String> {
    let (ret_info, infos) = match rid {
        Some(rid) => param_infos(rt, asm, rid, sig.params.len()),
        None => (ParamInfo::default(), vec![ParamInfo::default(); sig.params.len()]),
    };
    let mut params = Vec::with_capacity(sig.params.len());
    for (i, (p, info)) in sig.params.iter().zip(&infos).enumerate() {
        let t = rt.ts.type_of_sig_in(asm, p, generic)?;
        params.push(arg_of(rt, t, info, charset, mode).map_err(|e| format!("parameter #{}: {e}", i + 1))?);
    }
    let ret = match &sig.ret {
        SigType::Void => Ret::Void,
        r => {
            let t = rt.ts.type_of_sig_in(asm, r, generic)?;
            ret_of(rt, t, &ret_info, charset, mode).map_err(|e| format!("return value: {e}"))?
        }
    };
    let sig = lower(&params, &ret);
    Ok(Plan { params, ret, sig })
}

impl Plan {
    /// Whether native code can call managed code with this plan (a callback).
    pub(crate) fn check_callback(&self) -> Result<(), String> {
        for (i, a) in self.params.iter().enumerate() {
            let ok = matches!(
                a,
                Arg::Int { .. } | Arg::F32 | Arg::F64 | Arg::Word { .. } | Arg::Bool(_) | Arg::AnsiChar | Arg::Str(_) | Arg::Struct { .. } | Arg::Ref { kind: RefKind::Direct, .. }
            ) || match a {
                Arg::Array { index: Some(index), .. } => matches!(self.params.get(*index as usize), Some(Arg::Int { .. })),
                Arg::Array { count: Some(_), .. } => true,
                Arg::Ref { kind: RefKind::Str(_), .. } => true,
                Arg::Ref { kind: RefKind::Struct(layout), copy_out, .. } => !copy_out || layout.callback_output(),
                _ => false,
            };
            if !ok {
                return Err(format!("parameter #{} of a callback cannot be marshaled", i + 1));
            }
        }
        if matches!(self.ret, Ret::SafeHandle(_) | Ret::Delegate(_))
            || matches!(&self.ret, Ret::Struct { layout, .. } if !layout.callback_output())
        {
            return Err("the return value of a callback cannot be marshaled".into());
        }
        if self.sig.params.len() > ffi::MAX_CALLBACK_ARGS {
            return Err(format!("callbacks take at most {} native arguments", ffi::MAX_CALLBACK_ARGS));
        }
        Ok(())
    }
}
