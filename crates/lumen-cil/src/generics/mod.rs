//! Generics (P1-4): instantiation of generic types and methods, shared canonical code with a
//! runtime dictionary, specialised code for value-type instantiations, constraints and
//! variance, generic virtual methods, constrained and static abstract calls, `typeof(T)`
//! folding. Extension-op range: 208..=223.
//!
//! # Model
//!
//! - An instantiation is a runtime type of its own (`TypeSystem::instantiate_type`): own
//!   statics, own `.cctor` state, own method table. Its method and field descriptors are clones
//!   of the definition's with `SigType::Type` in place of the generic parameters.
//! - Code is compiled per *canonical* instantiation: every reference-type argument becomes
//!   `System.__Canon`, value-type arguments stay exact. `List<string>` and `List<object>` run one
//!   translation; `List<int>` and `List<long>` run one each (`TypeSystem::canonical`). Setting
//!   `LUMEN_CIL_NO_SHARE=1` compiles every instantiation on its own (no dictionary at all).
//! - The exact instantiation reaches shared code as upvalue 0 of the closure of the exact method
//!   (`Value::NInt` index of an interned [`GenericArgs`]), so delegates, `ldftn`, virtual
//!   dispatch and `.cctor` calls need no hidden argument: whoever holds the method value holds
//!   its context.
//! - An operand that depends on a shared parameter (`newobj List<!0>`, `ldsfld Holder<!!0>::x`,
//!   `call Foo<!0>::M`, `ldtoken !0`) is a *lookup*: the translator records it (`Lookup`) and
//!   emits [`GLOOKUP`], [`GLDSFLD`] or [`GSTSFLD`]; the runtime resolves it against the exact
//!   context on first use and caches it per context. Code variants (`lumen_vm::bytecode::Proto::
//!   variant`) specialise a shared prototype per exact context by folding those constants.
//! - `typeof(T) == typeof(X)`, `typeof(T).IsValueType` and `box T; brtrue` fold to constants when
//!   `T` is known, and the dead branch is not translated (`fold`).
//!
//! # Ops
//!
//! | op | words | semantics |
//! |---|---|---|
//! | [`GLOOKUP`] `A` | 2 | `R(A) =` the value of lookup `aux` for the closure's context: a type handle, or a method value |
//! | [`GLDSFLD`] `A` | 2 | `R(A) =` static field of lookup `aux` (running the exact owner's `.cctor`) |
//! | [`GSTSFLD`] `A` | 2 | static field of lookup `aux` `= R(A)` |
//! | [`GVMTARGET`] `A B C` | 2 | `R(A) =` the method value implementing method `aux` (a `MethodId`, or a lookup when `C` is 1) for the runtime type of the receiver `R(B)` |

mod compile;
mod constraints;
mod dispatch;
mod exec;
pub mod fold;
mod resolve;

pub use compile::{proto_for, MethodInst};
pub use constraints::{ConstraintError, Variance};
pub use exec::{ext, GLDSFLD, GLOOKUP, GSTSFLD, GVMTARGET};
pub use resolve::{LookupKind, Lookup};

use std::collections::HashMap;
use std::rc::Rc;

use crate::metadata::{AsmId, MethodSignature, SigType};
use crate::runtime::Runtime;
use crate::types::{FieldId, MethodId, Prim, TypeId, TypeKind};

/// Arguments for `!n` (class) and `!!n` (method).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct GenericArgs {
    pub class: Vec<TypeId>,
    pub method: Vec<TypeId>,
}

impl GenericArgs {
    pub fn is_empty(&self) -> bool {
        self.class.is_empty() && self.method.is_empty()
    }
}

/// All the instantiation state of a [`TypeSystem`](crate::types::TypeSystem).
pub struct Generics {
    pub(crate) types: HashMap<(TypeId, Vec<TypeId>), TypeId>,
    pub(crate) methods: HashMap<(MethodId, TypeId, GenericArgs), MethodId>,
    pub(crate) method_inst: HashMap<MethodId, MethodInst>,
    pub(crate) field_def: HashMap<FieldId, FieldId>,
    pub(crate) derived: HashMap<(u32, TypeId), TypeId>,
    named: HashMap<(String, String), TypeId>,
    ctxs: Vec<Rc<GenericArgs>>,
    ctx_ids: HashMap<GenericArgs, u32>,
    pub(crate) lookups: Vec<Lookup>,
    lookup_ids: HashMap<Lookup, u32>,
    resolved: HashMap<(u32, u32), exec::Resolved>,
    pub(crate) impls: dispatch::ImplCache,
    protos: HashMap<(MethodId, GenericArgs), Rc<lumen_vm::bytecode::Proto<Runtime>>>,
    /// Whether reference-type instantiations share code (`LUMEN_CIL_NO_SHARE` turns it off).
    pub share: bool,
}

impl Default for Generics {
    fn default() -> Self {
        Generics {
            types: HashMap::new(),
            methods: HashMap::new(),
            method_inst: HashMap::new(),
            field_def: HashMap::new(),
            derived: HashMap::new(),
            named: HashMap::new(),
            ctxs: Vec::new(),
            ctx_ids: HashMap::new(),
            lookups: Vec::new(),
            lookup_ids: HashMap::new(),
            resolved: HashMap::new(),
            impls: Default::default(),
            protos: HashMap::new(),
            share: std::env::var_os("LUMEN_CIL_NO_SHARE").is_none(),
        }
    }
}

impl Generics {
    /// The instantiation a method descriptor stands for: the IL source method and its arguments.
    pub fn method_inst(&self, m: MethodId) -> Option<&MethodInst> {
        self.method_inst.get(&m)
    }

    /// The definition field an instantiated field was cloned from.
    pub fn field_def(&self, f: FieldId) -> FieldId {
        self.field_def.get(&f).copied().unwrap_or(f)
    }

    /// The method that carries the IL of `m` (the generic definition for an instantiation).
    pub fn il_method(&self, m: MethodId) -> MethodId {
        self.method_inst.get(&m).map_or(m, |mi| mi.def)
    }

    /// The interned index of an exact context.
    pub fn ctx_id(&mut self, args: &GenericArgs) -> u32 {
        if let Some(&i) = self.ctx_ids.get(args) {
            return i;
        }
        let i = self.ctxs.len() as u32;
        self.ctxs.push(Rc::new(args.clone()));
        self.ctx_ids.insert(args.clone(), i);
        i
    }

    pub fn ctx(&self, id: u32) -> Option<Rc<GenericArgs>> {
        self.ctxs.get(id as usize).cloned()
    }

    pub fn lookup_index(&mut self, l: Lookup) -> u32 {
        if let Some(&i) = self.lookup_ids.get(&l) {
            return i;
        }
        let i = self.lookups.len() as u32;
        self.lookups.push(l);
        self.lookup_ids.insert(l, i);
        i
    }
}

/// `sig` with the generic parameters named by `args` replaced by their runtime types.
pub fn subst(sig: &SigType, args: &GenericArgs) -> SigType {
    match sig {
        SigType::Var(n) => args.class.get(*n as usize).map_or_else(|| sig.clone(), |&t| SigType::Type(t)),
        SigType::MVar(n) => args.method.get(*n as usize).map_or_else(|| sig.clone(), |&t| SigType::Type(t)),
        SigType::Ptr(e) => SigType::Ptr(Box::new(subst(e, args))),
        SigType::ByRef(e) => SigType::ByRef(Box::new(subst(e, args))),
        SigType::SzArray(e) => SigType::SzArray(Box::new(subst(e, args))),
        SigType::Array(e, r) => SigType::Array(Box::new(subst(e, args)), *r),
        SigType::GenericInst { value_type, def, args: a } => {
            SigType::GenericInst { value_type: *value_type, def: *def, args: a.iter().map(|x| subst(x, args)).collect() }
        }
        SigType::FnPtr(m) => SigType::FnPtr(Box::new(subst_method_sig(m, args))),
        other => other.clone(),
    }
}

pub fn subst_method_sig(sig: &MethodSignature, args: &GenericArgs) -> MethodSignature {
    MethodSignature {
        has_this: sig.has_this,
        generic_arity: sig.generic_arity,
        ret: subst(&sig.ret, args),
        params: sig.params.iter().map(|p| subst(p, args)).collect(),
    }
}

/// The primitive a `System.*` type name denotes.
pub fn prim_of_name(name: &str) -> Option<Prim> {
    Some(match name {
        "System.Boolean" => Prim::Bool,
        "System.Char" => Prim::Char,
        "System.SByte" => Prim::I1,
        "System.Byte" => Prim::U1,
        "System.Int16" => Prim::I2,
        "System.UInt16" => Prim::U2,
        "System.Int32" => Prim::I4,
        "System.UInt32" => Prim::U4,
        "System.Int64" => Prim::I8,
        "System.UInt64" => Prim::U8,
        "System.Single" => Prim::R4,
        "System.Double" => Prim::R8,
        "System.IntPtr" => Prim::IntPtr,
        "System.UIntPtr" => Prim::UIntPtr,
        _ => return None,
    })
}

fn prim_type_name(p: Prim) -> &'static str {
    match p {
        Prim::Bool => "Boolean",
        Prim::Char => "Char",
        Prim::I1 => "SByte",
        Prim::U1 => "Byte",
        Prim::I2 => "Int16",
        Prim::U2 => "UInt16",
        Prim::I4 => "Int32",
        Prim::U4 => "UInt32",
        Prim::I8 => "Int64",
        Prim::U8 => "UInt64",
        Prim::R4 => "Single",
        Prim::R8 => "Double",
        Prim::IntPtr => "IntPtr",
        Prim::UIntPtr => "UIntPtr",
    }
}

impl crate::types::TypeSystem {
    /// A type of the core library by name (`System`, `Int32`), loaded on first use.
    pub fn well_known(&mut self, ns: &str, name: &str) -> Result<TypeId, String> {
        let key = (ns.to_string(), name.to_string());
        if let Some(&t) = self.generics.named.get(&key) {
            return Ok(t);
        }
        let found = ["System.Private.CoreLib", "System.Runtime"].iter().find_map(|lib| {
            let asm = self.universe.assembly_named(lib)?;
            self.universe.find_in(asm, ns, name)
        });
        let d = found.ok_or_else(|| format!("core library type {ns}.{name} not found"))?;
        let t = self.type_from_def(d)?;
        self.generics.named.insert(key, t);
        Ok(t)
    }

    pub fn prim_type(&mut self, p: Prim) -> Result<TypeId, String> {
        self.well_known("System", prim_type_name(p))
    }

    /// `System.__Canon`, the stand-in for every reference-type argument of shared code.
    pub fn canon_type(&mut self) -> Result<TypeId, String> {
        self.well_known("System", "__Canon")
    }

    pub fn is_canon(&self, t: TypeId) -> bool {
        &*self.ty(t).name == "System.__Canon"
    }

    /// Whether `t` is, or is built from, `System.__Canon` (so its exact form is only known at
    /// run time).
    pub fn contains_canon(&self, t: TypeId) -> bool {
        let d = self.ty(t);
        self.is_canon(t) || d.element.is_some_and(|e| self.contains_canon(e)) || d.generic_args.iter().any(|&a| self.contains_canon(a))
    }

    /// Whether values of `t` are references (object, interface, delegate, array, string).
    pub fn is_ref_type(&self, t: TypeId) -> bool {
        matches!(self.ty(t).kind, TypeKind::Class | TypeKind::Interface | TypeKind::Delegate | TypeKind::SzArray | TypeKind::Array { .. })
    }

    pub fn is_value_type(&self, t: TypeId) -> bool {
        matches!(self.ty(t).kind, TypeKind::Struct | TypeKind::Enum | TypeKind::Primitive(_))
    }

    /// The canonical form of `t`: reference types become `System.__Canon`, instantiated value
    /// types canonicalise their arguments, everything else is itself. Identity when code
    /// sharing is off.
    pub fn canonical(&mut self, t: TypeId) -> TypeId {
        if !self.generics.share {
            return t;
        }
        if self.is_ref_type(t) {
            return self.canon_type().unwrap_or(t);
        }
        let (def, args) = match self.ty(t).generic_def {
            Some(d) => (d, self.ty(t).generic_args.clone()),
            None => return t,
        };
        let cargs: Vec<TypeId> = args.iter().map(|&a| self.canonical(a)).collect();
        if cargs == args {
            return t;
        }
        self.instantiate_type(def, &cargs).unwrap_or(t)
    }

    pub fn canonical_args(&mut self, a: &GenericArgs) -> GenericArgs {
        GenericArgs {
            class: a.class.iter().map(|&t| self.canonical(t)).collect(),
            method: a.method.iter().map(|&t| self.canonical(t)).collect(),
        }
    }

    /// The runtime type a signature type denotes in the context `args`.
    pub fn type_of_sig(&mut self, asm: AsmId, sig: &SigType, args: &GenericArgs) -> Result<TypeId, String> {
        Ok(match sig {
            SigType::Void => self.well_known("System", "Void")?,
            SigType::Bool => self.prim_type(Prim::Bool)?,
            SigType::Char => self.prim_type(Prim::Char)?,
            SigType::I1 => self.prim_type(Prim::I1)?,
            SigType::U1 => self.prim_type(Prim::U1)?,
            SigType::I2 => self.prim_type(Prim::I2)?,
            SigType::U2 => self.prim_type(Prim::U2)?,
            SigType::I4 => self.prim_type(Prim::I4)?,
            SigType::U4 => self.prim_type(Prim::U4)?,
            SigType::I8 => self.prim_type(Prim::I8)?,
            SigType::U8 => self.prim_type(Prim::U8)?,
            SigType::R4 => self.prim_type(Prim::R4)?,
            SigType::R8 => self.prim_type(Prim::R8)?,
            SigType::IntPtr => self.prim_type(Prim::IntPtr)?,
            SigType::UIntPtr => self.prim_type(Prim::UIntPtr)?,
            SigType::String => self.well_known("System", "String")?,
            SigType::Object => self.well_known("System", "Object")?,
            SigType::TypedRef => self.well_known("System", "TypedReference")?,
            SigType::Ptr(e) => {
                let e = self.type_of_sig(asm, e, args)?;
                self.derived_type(TypeKind::Pointer, e)
            }
            SigType::ByRef(e) => {
                let e = self.type_of_sig(asm, e, args)?;
                self.derived_type(TypeKind::ByRef, e)
            }
            SigType::SzArray(e) => {
                let e = self.type_of_sig(asm, e, args)?;
                self.derived_type(TypeKind::SzArray, e)
            }
            SigType::Array(e, rank) => {
                let e = self.type_of_sig(asm, e, args)?;
                self.derived_type(TypeKind::Array { rank: *rank }, e)
            }
            SigType::ValueType(tok) | SigType::Class(tok) => self.resolve_type_token(asm, *tok, args)?,
            SigType::Var(n) => *args.class.get(*n as usize).ok_or_else(|| format!("type parameter !{n} is not bound"))?,
            SigType::MVar(n) => *args.method.get(*n as usize).ok_or_else(|| format!("method type parameter !!{n} is not bound"))?,
            SigType::GenericInst { def, args: a, .. } => {
                let d = self.resolve_type_token(asm, *def, args)?;
                let targs: Vec<TypeId> = a.iter().map(|x| self.type_of_sig(asm, x, args)).collect::<Result<_, _>>()?;
                self.instantiate_type(d, &targs)?
            }
            SigType::FnPtr(_) => self.prim_type(Prim::IntPtr)?,
            SigType::Type(t) => *t,
        })
    }
}
