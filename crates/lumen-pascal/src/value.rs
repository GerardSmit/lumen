//! The value of a Pascal variable under the shared layout contract (16 bytes, tag at 0, payload
//! at 8; see `lumen_vm::value`). The compiler knows every static type, so a value only carries
//! what a `Variant` needs: all integer types are `Int` (kept in range by `CONV`), all floating
//! types `Float`, an enumeration is its ordinal.

use crate::obj::Obj;
use lumen_vm::heap::Gc;
use lumen_vm::string::Utf8Str;

/// Strings are indexed by UTF-16 unit from 1; the text is UTF-8 (an unpaired surrogate is kept
/// as in WTF-8, see `lumen_vm::string`).
pub type PStr = Utf8Str;

#[derive(Clone, Default)]
#[cfg_attr(target_pointer_width = "64", repr(u8))]
#[cfg_attr(all(target_pointer_width = "32", not(target_arch = "x86")), repr(C, u8))]
#[cfg_attr(target_arch = "x86", repr(C, u64, align(8)))]
pub enum Value {
    /// `nil`, and an unassigned `Variant`.
    #[default]
    Nil = 0,
    Bool(bool) = 1,
    Int(i64) = 2,
    Float(f64) = 3,
    Str(PStr) = 4,
    Char(u16) = 5,
    /// A static or dynamic array (`ObjKind::Array`).
    Array(Gc<Obj>) = 6,
    /// `ObjKind::Record`
    Record(Gc<Obj>) = 7,
    /// An instance of a host class (`ObjKind::Host`).
    Host(Gc<Obj>) = 8,
    /// A script procedure or a native (`ObjKind::Func` / `ObjKind::Native`).
    Func(Gc<Obj>) = 9,
    /// The storage of a variable others refer to (`ObjKind::Cell`): captured by a nested
    /// procedure, or passed as a `var` parameter. Never the value of a script expression.
    Cell(Gc<Obj>) = 10,
    /// What a `var` parameter that is no simple variable refers to (`ObjKind::Ref`).
    Ref(Gc<Obj>) = 11,
    /// `ObjKind::Set`
    Set(Gc<Obj>) = 12,
    /// A thrown exception (`ObjKind::Exc`). Never the value of a script expression.
    Exc(Gc<Obj>) = 13,
    /// The `Null` of a `Variant`.
    Null = 14,
}

// SAFETY: 16 bytes, tag at 0, number payloads at 8, `bool` at `VALUE_BOOL_OFFSET` (checked below);
// handles are one-pointer refcounted `Gc` / `Utf8Str`; tag 0 is `Nil`.
unsafe impl lumen_vm::value::VmValue for Value {
    const BOOL_TAG: u8 = 1;
}

lumen_vm::assert_value_layout!(Value, num: Value::Float(-1.5), bool: Value::Bool(true));

pub const T_NIL: u8 = 0;
pub const T_BOOL: u8 = 1;
pub const T_INT: u8 = 2;
pub const T_FLOAT: u8 = 3;
pub const T_STR: u8 = 4;
pub const T_FUNC: u8 = 9;
pub const T_CELL: u8 = 10;

/// The kinds of the values, by tag.
pub const KINDS: [u8; 15] = {
    use lumen_vm::kind::*;
    [
        ON_NIL, ON_BOOL, ON_INTEGER, ON_NUMBER, ON_TEXT, ON_TEXT, ON_LIST, ON_VALUE, ON_OBJECT, ON_FUNCTION, ON_OBJECT, ON_OBJECT,
        ON_SET, ON_OBJECT, ON_NULL,
    ]
};

impl Value {
    #[inline(always)]
    pub fn tag(&self) -> u8 {
        // SAFETY: `repr(u8)`: the first byte is the discriminant.
        unsafe { *(self as *const Value as *const u8) }
    }

    pub fn str(s: &str) -> Value {
        Value::Str(PStr::from(s))
    }

    pub fn string(s: String) -> Value {
        Value::Str(PStr::from(s))
    }

    /// The heap object behind a handle variant.
    #[inline]
    pub fn as_obj(&self) -> Option<&Gc<Obj>> {
        match self {
            Value::Array(g)
            | Value::Record(g)
            | Value::Host(g)
            | Value::Func(g)
            | Value::Cell(g)
            | Value::Ref(g)
            | Value::Set(g)
            | Value::Exc(g) => Some(g),
            _ => None,
        }
    }
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Nil => f.write_str("nil"),
            Value::Null => f.write_str("Null"),
            Value::Bool(b) => f.write_str(if *b { "True" } else { "False" }),
            Value::Int(n) => write!(f, "{n}"),
            Value::Float(x) => write!(f, "{x}"),
            Value::Str(s) => write!(f, "'{}'", s.as_str().replace('\'', "''")),
            Value::Char(c) => write!(f, "#{c}"),
            v => write!(f, "<{}>", crate::ops::kind_name(v)),
        }
    }
}
