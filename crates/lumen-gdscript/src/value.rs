//! The GDScript value (Godot's `Variant`) under the shared layout contract (16 bytes, tag at 0,
//! payload at 8; see `lumen_vm::value`). Strings use the shared string core (`Utf8Str`); every
//! heap value is one [`Gc<Obj>`] handle whose variant says what the object holds.

use crate::obj::{Obj, ObjKind};
use lumen_vm::heap::Gc;
use lumen_vm::string::Utf8Str;

/// A GDScript string (`String`, `StringName` and `NodePath` share the representation).
pub type GStr = Utf8Str;

#[derive(Clone, Default)]
#[cfg_attr(target_pointer_width = "64", repr(u8))]
#[cfg_attr(all(target_pointer_width = "32", not(target_arch = "x86")), repr(C, u8))]
#[cfg_attr(target_arch = "x86", repr(C, u64, align(8)))]
pub enum Value {
    #[default]
    Nil = 0,
    Bool(bool) = 1,
    Int(i64) = 2,
    Float(f64) = 3,
    Str(GStr) = 4,
    StrName(GStr) = 5,
    NodePath(GStr) = 6,
    Array(Gc<Obj>) = 7,
    Dict(Gc<Obj>) = 8,
    Packed(Gc<Obj>) = 9,
    /// An `Object`: a script instance, a native object or a coroutine state.
    Object(Gc<Obj>) = 10,
    Callable(Gc<Obj>) = 11,
    Signal(Gc<Obj>) = 12,
    /// A class as a value (a script class or a native / host class).
    Class(Gc<Obj>) = 13,
    /// A function: bytecode closure or native (internal; scripts see `Callable`s).
    Func(Gc<Obj>) = 14,
    /// A captured-and-assigned local (internal).
    Cell(Gc<Obj>) = 15,
    /// An instance of a host value type (a `lumen-bind` class: `Vector2`, `Color`, ...).
    Host(Gc<Obj>) = 16,
}

// SAFETY: 16 bytes, tag at 0, number payloads at 8, `bool` at `VALUE_BOOL_OFFSET` (checked below); handles
// are one-pointer refcounted `Gc` / `Utf8Str`; tag 0 is `Nil`.
unsafe impl lumen_vm::value::VmValue for Value {
    const BOOL_TAG: u8 = 1;
}

lumen_vm::assert_value_layout!(Value, num: Value::Float(-1.5), bool: Value::Bool(true));

pub const T_NIL: u8 = 0;
pub const T_BOOL: u8 = 1;
pub const T_INT: u8 = 2;
pub const T_FLOAT: u8 = 3;
pub const T_STR: u8 = 4;
pub const T_ARRAY: u8 = 7;
pub const T_DICT: u8 = 8;
pub const T_OBJECT: u8 = 10;
pub const T_FUNC: u8 = 14;
pub const T_CELL: u8 = 15;

/// The kinds of the values, by tag.
pub const KINDS: [u8; 17] = {
    use lumen_vm::kind::*;
    [
        ON_NIL, ON_BOOL, ON_INTEGER, ON_NUMBER, ON_TEXT, ON_SYMBOL, ON_TEXT, ON_LIST, ON_MAP, ON_TYPED, ON_OBJECT, ON_FUNCTION,
        ON_OBJECT, ON_CLASS, ON_FUNCTION, ON_OBJECT, ON_VALUE,
    ]
};

/// Godot's `Variant::Type` numbering (`TYPE_*` constants, `typeof`).
pub mod vt {
    pub const NIL: i64 = 0;
    pub const BOOL: i64 = 1;
    pub const INT: i64 = 2;
    pub const FLOAT: i64 = 3;
    pub const STRING: i64 = 4;
    pub const VECTOR2: i64 = 5;
    pub const COLOR: i64 = 20;
    pub const STRING_NAME: i64 = 21;
    pub const NODE_PATH: i64 = 22;
    pub const RID: i64 = 23;
    pub const OBJECT: i64 = 24;
    pub const CALLABLE: i64 = 25;
    pub const SIGNAL: i64 = 26;
    pub const DICTIONARY: i64 = 27;
    pub const ARRAY: i64 = 28;
    pub const PACKED_BYTE_ARRAY: i64 = 29;
    pub const MAX: i64 = 39;

    /// The type names `type_string` reports, by type id.
    pub const NAMES: [&str; 39] = [
        "Nil", "bool", "int", "float", "String", "Vector2", "Vector2i", "Rect2", "Rect2i", "Vector3",
        "Vector3i", "Transform2D", "Vector4", "Vector4i", "Plane", "Quaternion", "AABB", "Basis",
        "Transform3D", "Projection", "Color", "StringName", "NodePath", "RID", "Object", "Callable",
        "Signal", "Dictionary", "Array", "PackedByteArray", "PackedInt32Array", "PackedInt64Array",
        "PackedFloat32Array", "PackedFloat64Array", "PackedStringArray", "PackedVector2Array",
        "PackedVector3Array", "PackedColorArray", "PackedVector4Array",
    ];

    pub fn by_name(n: &str) -> Option<i64> {
        NAMES.iter().position(|x| *x == n).map(|i| i as i64)
    }
}

impl Value {
    #[inline(always)]
    pub fn tag(&self) -> u8 {
        // SAFETY: `repr(u8)`: the first byte is the discriminant.
        unsafe { *(self as *const Value as *const u8) }
    }

    #[inline]
    pub fn is_nil(&self) -> bool {
        matches!(self, Value::Nil)
    }

    pub fn str(s: &str) -> Value {
        Value::Str(GStr::from(s))
    }

    pub fn string(s: String) -> Value {
        Value::Str(GStr::from(s))
    }

    pub fn name(s: &str) -> Value {
        Value::StrName(GStr::from(s))
    }

    /// The heap object behind a handle variant.
    #[inline]
    pub fn as_obj(&self) -> Option<&Gc<Obj>> {
        match self {
            Value::Array(g)
            | Value::Dict(g)
            | Value::Packed(g)
            | Value::Object(g)
            | Value::Callable(g)
            | Value::Signal(g)
            | Value::Class(g)
            | Value::Func(g)
            | Value::Cell(g)
            | Value::Host(g) => Some(g),
            _ => None,
        }
    }

    /// The text of a `String`, `StringName` or `NodePath`.
    #[inline]
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Value::Str(s) | Value::StrName(s) | Value::NodePath(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// `String` or `StringName` (they compare and hash alike).
    #[inline]
    pub fn as_string_like(&self) -> Option<&str> {
        match self {
            Value::Str(s) | Value::StrName(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }

    /// A number as a float (`int` converts).
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Float(f) => Some(*f),
            _ => None,
        }
    }

    pub fn identity(&self) -> usize {
        match self {
            Value::Str(s) | Value::StrName(s) | Value::NodePath(s) => s.as_ptr() as usize,
            v => v.as_obj().map_or(0, |g| Gc::as_ptr(g) as usize),
        }
    }

    /// Godot's `typeof()` id (host value types answer through their class).
    pub fn type_id(&self) -> i64 {
        match self {
            Value::Nil => vt::NIL,
            Value::Bool(_) => vt::BOOL,
            Value::Int(_) => vt::INT,
            Value::Float(_) => vt::FLOAT,
            Value::Str(_) => vt::STRING,
            Value::StrName(_) => vt::STRING_NAME,
            Value::NodePath(_) => vt::NODE_PATH,
            Value::Array(_) => vt::ARRAY,
            Value::Dict(_) => vt::DICTIONARY,
            Value::Packed(g) => match &g.borrow().kind {
                ObjKind::Packed(p) => p.kind().type_id(),
                _ => vt::NIL,
            },
            Value::Object(_) | Value::Class(_) => vt::OBJECT,
            Value::Callable(_) | Value::Func(_) => vt::CALLABLE,
            Value::Signal(_) => vt::SIGNAL,
            Value::Cell(_) => vt::NIL,
            Value::Host(g) => match &g.borrow().kind {
                ObjKind::Host(h) => h.type_id,
                _ => vt::NIL,
            },
        }
    }

    /// The Variant type name of the value (`Object` for any object), as Godot's messages show.
    pub fn variant_name(&self) -> String {
        let id = self.type_id();
        vt::NAMES.get(id as usize).copied().unwrap_or("Variant").to_string()
    }
}

impl From<i64> for Value {
    fn from(n: i64) -> Value {
        Value::Int(n)
    }
}
impl From<f64> for Value {
    fn from(n: f64) -> Value {
        Value::Float(n)
    }
}
impl From<bool> for Value {
    fn from(b: bool) -> Value {
        Value::Bool(b)
    }
}
impl From<&str> for Value {
    fn from(s: &str) -> Value {
        Value::str(s)
    }
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Nil => f.write_str("null"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Int(n) => write!(f, "{n}"),
            Value::Float(x) => write!(f, "{x}"),
            Value::Str(s) => write!(f, "{:?}", s.as_str()),
            Value::StrName(s) => write!(f, "&{:?}", s.as_str()),
            Value::NodePath(s) => write!(f, "^{:?}", s.as_str()),
            v => write!(f, "<{} {:#x}>", v.variant_name(), v.identity()),
        }
    }
}

/// The splitmix64 finalizer.
#[inline]
pub fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}
