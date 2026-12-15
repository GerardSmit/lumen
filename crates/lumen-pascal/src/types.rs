//! Static types.

use std::rc::Rc;

use crate::ast::ParamMode;
use crate::extops::Conv;

pub type TypeRef = Rc<Type>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntTy {
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    I64,
    /// Kept as the `i64` with the same bits.
    U64,
}

impl IntTy {
    pub fn conv(self) -> Conv {
        match self {
            IntTy::U8 => Conv::U8,
            IntTy::I8 => Conv::I8,
            IntTy::U16 => Conv::U16,
            IntTy::I16 => Conv::I16,
            IntTy::U32 => Conv::U32,
            IntTy::I32 => Conv::I32,
            IntTy::I64 | IntTy::U64 => Conv::I64,
        }
    }
    pub fn size(self) -> i64 {
        match self {
            IntTy::U8 | IntTy::I8 => 1,
            IntTy::U16 | IntTy::I16 => 2,
            IntTy::U32 | IntTy::I32 => 4,
            IntTy::I64 | IntTy::U64 => 8,
        }
    }
    pub fn range(self) -> (i64, i64) {
        match self {
            IntTy::U8 => (0, 255),
            IntTy::I8 => (-128, 127),
            IntTy::U16 => (0, 65535),
            IntTy::I16 => (-32768, 32767),
            IntTy::U32 => (0, u32::MAX as i64),
            IntTy::I32 => (i32::MIN as i64, i32::MAX as i64),
            IntTy::I64 => (i64::MIN, i64::MAX),
            IntTy::U64 => (0, -1),
        }
    }
    /// `n` cut to the type.
    pub fn wrap(self, n: i64) -> i64 {
        match self {
            IntTy::U8 => n as u8 as i64,
            IntTy::I8 => n as i8 as i64,
            IntTy::U16 => n as u16 as i64,
            IntTy::I16 => n as i16 as i64,
            IntTy::U32 => n as u32 as i64,
            IntTy::I32 => n as i32 as i64,
            IntTy::I64 | IntTy::U64 => n,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RealTy {
    Single,
    /// `Double` and `Extended`.
    Double,
    Currency,
}

/// Two nominal types (enumerations, records) are the same when they are the same `Rc`.
#[derive(Clone, Debug)]
pub enum Type {
    Bool,
    Int(IntTy),
    Real(RealTy),
    Char,
    Str,
    Variant,
    Enum(Rc<EnumType>),
    /// The element type is an enumeration, `Boolean`, `Char` or `Byte`.
    Set(TypeRef),
    /// A dynamic array.
    Array(TypeRef),
    /// `array of const` (a parameter): an array of variants.
    ConstArray,
    StaticArray { lo: i64, hi: i64, elem: TypeRef },
    Record(Rc<RecordType>),
    /// Index in `Env::classes`.
    Class(u32),
    Proc(Rc<Sig>),
    /// The type of `nil`.
    Nil,
}

#[derive(Debug)]
pub struct EnumType {
    pub name: Rc<str>,
    /// Names and ordinals, in declaration order.
    pub values: Vec<(Rc<str>, i64)>,
}

impl EnumType {
    pub fn max(&self) -> i64 {
        self.values.iter().map(|v| v.1).max().unwrap_or(0)
    }
}

#[derive(Debug)]
pub struct RecordType {
    pub name: Rc<str>,
    pub fields: Vec<(Rc<str>, TypeRef)>,
}

impl RecordType {
    pub fn field(&self, name: &str) -> Option<(usize, &TypeRef)> {
        self.fields.iter().position(|f| f.0.eq_ignore_ascii_case(name)).map(|i| (i, &self.fields[i].1))
    }
}

#[derive(Clone, Debug, Default)]
pub struct Sig {
    pub params: Vec<SigParam>,
    pub ret: Option<TypeRef>,
}

#[derive(Clone, Debug)]
pub struct SigParam {
    pub name: Rc<str>,
    pub mode: ParamMode,
    /// `None`: untyped, any variable.
    pub ty: Option<TypeRef>,
    /// May be left out (host functions only).
    pub optional: bool,
}

impl SigParam {
    /// Whether the argument must be a variable.
    pub fn by_ref(&self) -> bool {
        matches!(self.mode, ParamMode::Var | ParamMode::Out)
    }
}

impl Type {
    pub fn is_ordinal(&self) -> bool {
        matches!(self, Type::Bool | Type::Int(_) | Type::Char | Type::Enum(_))
    }
    pub fn is_number(&self) -> bool {
        matches!(self, Type::Int(_) | Type::Real(_))
    }
    /// A value an assignment copies.
    pub fn is_copied(&self) -> bool {
        matches!(self, Type::Record(_) | Type::StaticArray { .. })
    }
    /// The smallest and largest ordinal.
    pub fn ordinal_range(&self) -> Option<(i64, i64)> {
        match self {
            Type::Bool => Some((0, 1)),
            Type::Int(t) => Some(t.range()),
            Type::Char => Some((0, 65535)),
            Type::Enum(e) => Some((0, e.max())),
            _ => None,
        }
    }
    pub fn size(&self) -> i64 {
        match self {
            Type::Bool => 1,
            Type::Int(t) => t.size(),
            Type::Real(RealTy::Single) => 4,
            Type::Real(_) => 8,
            Type::Char => 2,
            Type::Variant => 16,
            Type::Enum(e) => match e.max() {
                ..=255 => 1,
                ..=65535 => 2,
                _ => 4,
            },
            Type::Set(_) => 32,
            Type::StaticArray { lo, hi, elem } => (hi - lo + 1) * elem.size(),
            Type::Record(r) => r.fields.iter().map(|f| f.1.size()).sum(),
            _ => 8,
        }
    }
}

/// Whether two types are the same type.
pub fn same(a: &Type, b: &Type) -> bool {
    match (a, b) {
        (Type::Bool, Type::Bool)
        | (Type::Char, Type::Char)
        | (Type::Str, Type::Str)
        | (Type::Variant, Type::Variant)
        | (Type::ConstArray, Type::ConstArray)
        | (Type::Nil, Type::Nil) => true,
        (Type::Int(x), Type::Int(y)) => x == y,
        (Type::Real(x), Type::Real(y)) => x == y,
        (Type::Enum(x), Type::Enum(y)) => Rc::ptr_eq(x, y),
        (Type::Record(x), Type::Record(y)) => Rc::ptr_eq(x, y),
        (Type::Class(x), Type::Class(y)) => x == y,
        (Type::Set(x), Type::Set(y)) | (Type::Array(x), Type::Array(y)) => same(x, y),
        (Type::StaticArray { lo, hi, elem }, Type::StaticArray { lo: l, hi: h, elem: e }) => lo == l && hi == h && same(elem, e),
        (Type::Proc(x), Type::Proc(y)) => same_sig(x, y),
        _ => false,
    }
}

/// Whether two signatures take and return the same types in the same way (names do not matter).
pub fn same_sig(a: &Sig, b: &Sig) -> bool {
    let ty = |x: &Option<TypeRef>, y: &Option<TypeRef>| match (x, y) {
        (None, None) => true,
        (Some(x), Some(y)) => same(x, y),
        _ => false,
    };
    ty(&a.ret, &b.ret)
        && a.params.len() == b.params.len()
        && a.params.iter().zip(&b.params).all(|(x, y)| {
            let mode = |p: &SigParam| if p.by_ref() { Some(p.mode) } else { None };
            mode(x) == mode(y) && ty(&x.ty, &y.ty)
        })
}
