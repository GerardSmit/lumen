//! Owned signatures. `cildec` borrows the image for the lifetime of its signature types; the
//! runtime keeps signatures for as long as a method lives, so they are copied into these.
//!
//! Type tokens inside a signature (`Class`, `ValueType`, `GenericInst::def`) are tokens of the
//! assembly the signature was read from (`TypeDef`, `TypeRef` or `TypeSpec`).

use cildec::signature as sg;
use cildec::Token;

#[derive(Clone, Debug, PartialEq)]
pub enum SigType {
    Void,
    Bool,
    Char,
    I1,
    U1,
    I2,
    U2,
    I4,
    U4,
    I8,
    U8,
    R4,
    R8,
    String,
    Object,
    TypedRef,
    IntPtr,
    UIntPtr,
    Ptr(Box<SigType>),
    ByRef(Box<SigType>),
    ValueType(Token),
    Class(Token),
    /// A generic parameter of the enclosing type.
    Var(u32),
    /// A generic parameter of the enclosing method.
    MVar(u32),
    /// Bounds participate in signature matching even though array type
    /// identity at run time depends only on element type and rank.
    Array(Box<SigType>, Box<sg::ArrayShape>),
    SzArray(Box<SigType>),
    GenericInst { value_type: bool, def: Token, args: Vec<SigType> },
    FnPtr(Box<MethodSignature>),
    /// An already resolved runtime type: what a generic parameter becomes once its instantiation is known.
    Type(crate::types::TypeId),
}

impl SigType {
    pub fn from_cildec(t: &sg::Type<'_>) -> SigType {
        use sg::Type as T;
        match t {
            T::Void => SigType::Void,
            T::Boolean => SigType::Bool,
            T::Char => SigType::Char,
            T::I1 => SigType::I1,
            T::U1 => SigType::U1,
            T::I2 => SigType::I2,
            T::U2 => SigType::U2,
            T::I4 => SigType::I4,
            T::U4 => SigType::U4,
            T::I8 => SigType::I8,
            T::U8 => SigType::U8,
            T::R4 => SigType::R4,
            T::R8 => SigType::R8,
            T::String => SigType::String,
            T::Object => SigType::Object,
            T::TypedByRef => SigType::TypedRef,
            T::IntPtr => SigType::IntPtr,
            T::UIntPtr => SigType::UIntPtr,
            T::Ptr(_, e) => SigType::Ptr(Box::new(Self::from_cildec(e))),
            T::ByRef(e) => SigType::ByRef(Box::new(Self::from_cildec(e))),
            T::ValueType(t) => SigType::ValueType(*t),
            T::Class(t) => SigType::Class(*t),
            T::Var(n) => SigType::Var(*n),
            T::MVar(n) => SigType::MVar(*n),
            T::Array(e, shape) => SigType::Array(Box::new(Self::from_cildec(e)), Box::new(shape.clone())),
            T::SzArray(_, e) => SigType::SzArray(Box::new(Self::from_cildec(e))),
            T::GenericInst { is_value_type, def, args } => SigType::GenericInst {
                value_type: *is_value_type,
                def: *def,
                args: args.iter().map(Self::from_cildec).collect(),
            },
            T::FnPtr(m) => SigType::FnPtr(Box::new(MethodSignature::from_cildec(m))),
            T::Modified(_, e) | T::Pinned(e) => Self::from_cildec(e),
            _ => SigType::Object,
        }
    }

    pub fn from_param(p: &sg::Param<'_>) -> SigType {
        let t = Self::from_cildec(&p.type_);
        if p.by_ref {
            SigType::ByRef(Box::new(t))
        } else {
            t
        }
    }

    /// A short, assembly-independent name used to key internal calls (`i4`, `string`, `?`).
    pub fn short_name(&self) -> &'static str {
        match self {
            SigType::Void => "void",
            SigType::Bool => "bool",
            SigType::Char => "char",
            SigType::I1 => "i1",
            SigType::U1 => "u1",
            SigType::I2 => "i2",
            SigType::U2 => "u2",
            SigType::I4 => "i4",
            SigType::U4 => "u4",
            SigType::I8 => "i8",
            SigType::U8 => "u8",
            SigType::R4 => "r4",
            SigType::R8 => "r8",
            SigType::String => "string",
            SigType::Object => "object",
            SigType::IntPtr => "i",
            SigType::UIntPtr => "u",
            _ => "?",
        }
    }
}

/// A signature as read from metadata, or with each operand resolved
/// to an exact runtime type (or a relocatable image type index).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MethodSignature<T = SigType> {
    pub has_this: bool,
    pub generic_arity: u32,
    /// An unmanaged calling convention (`delegate* unmanaged`, a `calli` to native code).
    pub unmanaged: bool,
    /// A managed vararg definition has only fixed parameters. MemberRef
    /// call sites additionally describe the arguments after the sentinel.
    pub vararg: bool,
    pub vararg_params: Vec<T>,
    pub ret: T,
    pub params: Vec<T>,
}

impl<T> MethodSignature<T> {
    pub(crate) fn try_map_types<U, E>(&self, mut f: impl FnMut(&T) -> Result<U, E>) -> Result<MethodSignature<U>, E> {
        Ok(MethodSignature {
            has_this: self.has_this,
            generic_arity: self.generic_arity,
            unmanaged: self.unmanaged,
            vararg: self.vararg,
            ret: f(&self.ret)?,
            params: self.params.iter().map(&mut f).collect::<Result<_, _>>()?,
            vararg_params: self.vararg_params.iter().map(f).collect::<Result<_, _>>()?,
        })
    }

    pub(crate) fn types(&self) -> impl Iterator<Item = &T> {
        std::iter::once(&self.ret).chain(&self.params).chain(&self.vararg_params)
    }
}

impl MethodSignature {
    /// `void ()`.
    pub fn empty() -> MethodSignature {
        MethodSignature {
            has_this: false, generic_arity: 0, unmanaged: false, vararg: false,
            vararg_params: Vec::new(), ret: SigType::Void, params: Vec::new(),
        }
    }

    pub fn from_cildec(m: &sg::MethodSig<'_>) -> MethodSignature {
        MethodSignature {
            has_this: m.has_this,
            generic_arity: m.calling_convention.generic_param_count(),
            unmanaged: m.calling_convention.is_unmanaged(),
            vararg: m.calling_convention == sg::CallConv::VarArg,
            vararg_params: m.vararg_params.iter().map(SigType::from_param).collect(),
            ret: SigType::from_param(&m.return_type),
            params: m.params.iter().map(SigType::from_param).collect(),
        }
    }

    /// Fixed arguments, including `this`. A vararg call site additionally
    /// pushes the optional types in `vararg_params`.
    pub fn arg_count(&self) -> usize {
        self.params.len() + self.has_this as usize
    }

    pub fn returns_value(&self) -> bool {
        self.ret != SigType::Void
    }

    /// The internal-call key suffix, `(i4,string)`.
    pub fn short_params(&self) -> String {
        let names: Vec<&str> = self.params.iter().map(SigType::short_name).collect();
        format!("({})", names.join(","))
    }
}
