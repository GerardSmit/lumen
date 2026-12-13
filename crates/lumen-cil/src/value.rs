//! The CIL value under the shared layout contract (16 bytes, tag at offset 0, payload at 8; see
//! `lumen_vm::value`).
//!
//! The evaluation stack types of ECMA-335 each get a tag: `int32`, `int64`, `native int`, the
//! two float widths (`R4` and `R8` stay distinct, so arithmetic rounds the way the declared type
//! says), object references and managed pointers. `null` is tag 0.
//!
//! Small integers (`bool`, `char`, `int8`..`uint32`) are `int32` values on the stack; the
//! narrow types only exist in field and array storage, where loads widen and stores narrow.
//!
//! Strings are `Value::Str` on the shared string core (`lumen_vm::string::Utf8Str`); P1-1 decides
//! whether `System.String` stays a value variant or becomes a heap object kind (the tag
//! stays reserved either way).

use lumen_vm::heap::Gc;
use lumen_vm::string::Utf8Str;

use crate::heap::Obj;

/// A payload narrower than a word, placed at offset 8 like every other payload.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
#[repr(C, align(8))]
pub struct W<T: Copy>(pub T);

/// The native integer is 64 bits wide (CoreCLR's 64-bit CoreLib: `IntPtr.Size == 8`).
pub const NATIVE_BITS: u32 = 64;

#[derive(Clone, Default)]
#[repr(u8)]
pub enum Value {
    /// `null`, and the zero value of every reference-typed local.
    #[default]
    Null = 0,
    I4(W<i32>) = 1,
    I8(i64) = 2,
    R4(W<f32>) = 3,
    R8(f64) = 4,
    /// `native int`: the `i64` is sign-extended from the declared width.
    NInt(i64) = 5,
    /// A managed pointer (`&`) or an unmanaged one: an opaque word. P1-2 defines its encoding.
    Ptr(usize) = 6,
    /// Reserved: the layout contract needs a boolean variant; IL booleans are `int32` 0 / 1.
    Bool(bool) = 7,
    Str(Utf8Str) = 8,
    Obj(Gc<Obj>) = 9,
    /// A method (managed or internal call) as a callable value.
    Func(Gc<Obj>) = 10,
    /// A captured-and-assigned local (internal).
    Cell(Gc<Obj>) = 11,
    /// A managed pointer to value slot `idx` of a heap object (a field, a cell, a static, an
    /// array element). The object stays alive through the pointer. A pointer to a whole
    /// struct is the struct's own `Obj`; an unmanaged address is a `NInt`.
    Ref { idx: u32, obj: Gc<Obj> } = 12,
}

// SAFETY: 16 bytes, tag at 0, number payloads at 8 (the narrow ones through `W`), `bool` at
// byte 1 (checked below); handles are one-pointer refcounted `Gc` / `Utf8Str`; tag 0 is `Null`.
unsafe impl lumen_vm::value::VmValue for Value {
    const BOOL_TAG: u8 = T_BOOL;
}

lumen_vm::assert_value_layout!(Value, num: Value::R8(-1.5), bool: Value::Bool(true));

pub const T_NULL: u8 = 0;
pub const T_I4: u8 = 1;
pub const T_I8: u8 = 2;
pub const T_R4: u8 = 3;
pub const T_R8: u8 = 4;
pub const T_NINT: u8 = 5;
pub const T_PTR: u8 = 6;
pub const T_BOOL: u8 = 7;
pub const T_STR: u8 = 8;
pub const T_OBJ: u8 = 9;
pub const T_FUNC: u8 = 10;
pub const T_CELL: u8 = 11;
pub const T_REF: u8 = 12;

impl Value {
    #[inline(always)]
    pub fn tag(&self) -> u8 {
        // SAFETY: `repr(u8)`: the first byte is the discriminant.
        unsafe { *(self as *const Value as *const u8) }
    }

    #[inline(always)]
    pub fn i4(x: i32) -> Value {
        Value::I4(W(x))
    }

    #[inline(always)]
    pub fn r4(x: f32) -> Value {
        Value::R4(W(x))
    }

    #[inline(always)]
    pub fn bool(b: bool) -> Value {
        Value::I4(W(b as i32))
    }

    pub fn str(s: &str) -> Value {
        Value::Str(Utf8Str::from(s))
    }

    pub fn string(s: String) -> Value {
        Value::Str(Utf8Str::from(s))
    }

    #[inline]
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    #[inline]
    pub fn as_i4(&self) -> Option<i32> {
        match self {
            Value::I4(W(x)) => Some(*x),
            _ => None,
        }
    }

    /// An `int32`, `int64` or `native int` as a sign-extended `i64`.
    #[inline]
    pub fn as_integer(&self) -> Option<i64> {
        match self {
            Value::I4(W(x)) => Some(*x as i64),
            Value::I8(x) | Value::NInt(x) => Some(*x),
            _ => None,
        }
    }

    /// A float of either width as `f64`.
    #[inline]
    pub fn as_float(&self) -> Option<f64> {
        match self {
            Value::R4(W(x)) => Some(*x as f64),
            Value::R8(x) => Some(*x),
            _ => None,
        }
    }

    /// Identity of a reference (`ceq` on object references).
    pub fn identity(&self) -> usize {
        match self {
            Value::Str(s) => s.as_ptr() as usize,
            Value::Obj(g) | Value::Func(g) | Value::Cell(g) | Value::Ref { obj: g, .. } => Gc::as_ptr(g) as usize,
            Value::Ptr(p) => *p,
            _ => 0,
        }
    }

    /// The type name `ECMA-335` calls the stack type, for diagnostics.
    pub fn kind_name(&self) -> &'static str {
        match self {
            Value::Null => "null",
            Value::I4(_) => "int32",
            Value::I8(_) => "int64",
            Value::R4(_) => "float32",
            Value::R8(_) => "float64",
            Value::NInt(_) => "native int",
            Value::Ptr(_) => "pointer",
            Value::Bool(_) => "bool",
            Value::Str(_) => "string",
            Value::Obj(_) => "object",
            Value::Func(_) => "method",
            Value::Cell(_) => "cell",
            Value::Ref { .. } => "managed pointer",
        }
    }
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Null => f.write_str("null"),
            Value::I4(W(x)) => write!(f, "{x}"),
            Value::I8(x) => write!(f, "{x}L"),
            Value::R4(W(x)) => write!(f, "{x}f"),
            Value::R8(x) => write!(f, "{x}"),
            Value::NInt(x) => write!(f, "{x}n"),
            Value::Ptr(p) => write!(f, "&{p:#x}"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Str(s) => write!(f, "{:?}", s.as_str()),
            v => write!(f, "<{} {:#x}>", v.kind_name(), v.identity()),
        }
    }
}
