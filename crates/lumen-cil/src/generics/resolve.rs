//! Resolving type, method and field tokens inside a generic context, and the lookup records the
//! translator keeps for operands that depend on a shared parameter.

use std::rc::Rc;

use cildec::{TableId, Token};

use super::GenericArgs;
use crate::metadata::assembly::{parse_method_sig, Result};
use crate::metadata::{AsmId, MethodSignature};
use crate::types::{FieldId, MethodId, TypeId, TypeSystem};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LookupKind {
    /// A runtime type handle (`ldtoken`, and the type operand of object and array ops).
    Type,
    /// The `System.Type` object of a type (`typeof`).
    TypeObject,
    /// A MethodBase or FieldInfo referenced by a shared ldtoken.
    MemberHandle,
    /// A method value (call targets).
    Method,
    /// A static field (`ldsfld` / `stsfld`).
    Field,
}

/// An operand of shared code that is resolved per exact context: which token of which assembly,
/// and what is wanted of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Lookup {
    pub kind: LookupKind,
    pub asm: AsmId,
    pub token: Token,
}

impl TypeSystem {
    /// The type a `TypeDef`, `TypeRef` or `TypeSpec` token names in the context `args`.
    pub fn resolve_type_token(&mut self, asm: AsmId, token: Token, args: &GenericArgs) -> Result<TypeId> {
        match token.table() {
            Some(TableId::TypeSpec) => {
                let sig = self.universe.get(asm).clone().type_spec_sig(token.rid())?;
                self.type_of_sig_in(asm, &sig, args)
            }
            Some(TableId::TypeDef | TableId::TypeRef) => {
                let d = self
                    .universe
                    .resolve_type(asm, token)
                    .ok_or_else(|| format!("cannot resolve type {}", self.token_type_name(asm, token).unwrap_or_default()))?;
                self.type_from_def(d)
            }
            _ => Err(format!("bad type token {:#x}", token.value())),
        }
    }

    /// The method a `MethodSpec` row names in the context `args`.
    pub fn resolve_method_spec(&mut self, asm: AsmId, rid: u32, args: &GenericArgs) -> Result<MethodId> {
        let a = self.universe.get(asm).clone();
        let (inner, sig_args) = a.method_spec(rid)?;
        let margs: Vec<TypeId> = sig_args.iter().map(|s| self.type_of_sig_in(asm, s, args)).collect::<Result<_>>()?;
        let m = match self.resolve_callee_in(asm, inner, args)? {
            super::super::types::CallTarget::Method(m) => m,
            super::super::types::CallTarget::Icall { key, .. } => return Err(format!("generic internal call {key} is not supported")),
            super::super::types::CallTarget::ArrayMethod { .. } => return Err("generic array method".into()),
        };
        self.instantiate_method(m, &margs)
    }

    /// The method named `name` with member-reference signature `sig` on the (instantiated) type
    /// `owner`: found among the definition's methods by name and signature, then taken from the
    /// instantiation at the same position.
    pub fn member_of_instance(&mut self, owner: TypeId, asm: AsmId, name: &str, sig: &MethodSignature) -> Result<MethodId> {
        let def = self.ty(owner).generic_def.unwrap_or(owner);
        let def_methods = self.ty(def).methods.clone();
        let found = def_methods.iter().position(|&m| {
            let md = self.method(m);
            *md.name == *name && self.sigs_match(asm, sig, md.asm, md.sig())
        });
        if let Some(i) = found {
            return Ok(self.ty(owner).methods[i]);
        }
        if !matches!(name, ".ctor" | ".cctor") {
            // A MemberRef may name an inherited member through a constructed
            // derived type. In that case the declaring type and the named
            // type can bind their generic arguments in different orders.
            let ctx = GenericArgs { class: self.ty(owner).generic_args.clone(), method: Vec::new() };
            let exact = super::subst_method_sig(sig, &ctx);
            let mut base = self.base_of(owner);
            while let Some(t) = base {
                if let Some(&m) = self.ty(t).methods.iter().find(|&&m| {
                    let md = self.method(m);
                    md.name == name && self.sigs_match(asm, &exact, md.asm, md.sig())
                }) {
                    return Ok(m);
                }
                base = self.base_of(t);
            }
        }
        Err(format!("method not found: {}::{name}", self.ty(owner).name))
    }

    /// The field a `Field` or `MemberRef` token names in the context `args` (a field of an
    /// instantiated type is the instantiation's own descriptor, with its own statics).
    pub fn resolve_field_token(&mut self, asm: AsmId, token: Token, args: &GenericArgs) -> Result<FieldId> {
        match token.table() {
            Some(TableId::Field) => {
                let f = self.field_from_def(asm, token.rid())?;
                let owner = self.field(f).owner;
                let params = self.ty(owner).generic_params as usize;
                if params > 0 && args.class.len() == params {
                    let inst = self.instantiate_type(owner, &args.class)?;
                    return self.field_of_instance(inst, f);
                }
                Ok(f)
            }
            Some(TableId::MemberRef) => {
                let a = self.universe.get(asm).clone();
                let info = a.member_ref(token.rid())?;
                let owner = match info.parent.table() {
                    Some(TableId::TypeSpec | TableId::TypeRef | TableId::TypeDef) => self.resolve_type_token(asm, info.parent, args)?,
                    _ => return Err(format!("unsupported field reference parent for {}", info.name)),
                };
                let mut cur = Some(owner);
                while let Some(c) = cur {
                    if let Some(&f) = self.ty(c).fields.iter().find(|&&f| *self.field(f).name == *info.name) {
                        return Ok(f);
                    }
                    cur = self.base_of(c);
                }
                Err(format!("field not found: {}::{}", self.ty(owner).name, info.name))
            }
            _ => Err(format!("bad field token {:#x}", token.value())),
        }
    }

    /// The descriptor of definition field `def_field` on the instantiation `inst`.
    pub fn field_of_instance(&mut self, inst: TypeId, def_field: FieldId) -> Result<FieldId> {
        let def = self.ty(inst).generic_def.ok_or("not an instantiation")?;
        let i = self.ty(def).fields.iter().position(|&f| f == def_field).ok_or("field of another type")?;
        Ok(self.ty(inst).fields[i])
    }

    /// The signature of a `MemberRef` blob (for callers that decide before resolving).
    pub fn member_ref_sig(&self, asm: AsmId, rid: u32) -> Result<Rc<MethodSignature>> {
        let a = self.universe.get(asm).clone();
        Ok(Rc::new(parse_method_sig(a.member_ref(rid)?.sig)?))
    }
}
