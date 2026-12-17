//! Instantiated generic types, methods and fields, and derived types (arrays, byrefs, pointers).
//!
//! An instantiation is a descriptor of its own: `List<int>` and `List<string>` have separate
//! statics, `.cctor` state and method tables, the way CoreCLR's instantiated method tables do.
//! Their method and field descriptors are clones of the definition's with the generic parameters
//! substituted in the signature (`SigType::Type`); the IL is shared per canonical form (see
//! `crate::generics`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use super::{FieldDesc, FieldId, MethodDesc, MethodId, Prim, Store, TypeDesc, TypeId, TypeKind, TypeSystem};
use crate::generics::{subst, GenericArgs, MethodInst};
use crate::metadata::assembly::Result;
use crate::metadata::MethodSignature;
use crate::types::method_table::flags as mtf;
use crate::value::Value;

/// Keep signature storage off ordinary type descriptors. The decoder
/// strips custom modifiers and normalizes unmanaged calling conventions.
/// The resolved signature still distinguishes managed from unmanaged,
/// byrefs from pointers and every nested return and argument type.
#[derive(Default)]
pub(super) struct FunctionTypes {
    by_signature: HashMap<Rc<MethodSignature<TypeId>>, TypeId>,
    signatures: Vec<Rc<MethodSignature<TypeId>>>,
}

impl TypeSystem {
    pub(crate) fn function_pointer_type(&mut self, sig: MethodSignature<TypeId>) -> TypeId {
        if let Some(&id) = self.functions.by_signature.get(&sig) {
            return id;
        }
        let kind = TypeKind::FunctionPointer(self.functions.signatures.len() as u32);
        let flags = sig.types().fold(0, |f, &t| f | self.ty(t).mt.flags) & mtf::CONTAINS_GENERIC_VARIABLES;
        let id = self.push_type(|id| TypeDesc::blank(id, kind, "".into(), flags));
        let sig = Rc::new(sig);
        self.functions.signatures.push(sig.clone());
        self.functions.by_signature.insert(sig, id);
        id
    }

    pub(crate) fn function_signature(&self, t: TypeId) -> Option<&MethodSignature<TypeId>> {
        let TypeKind::FunctionPointer(i) = self.ty(t).kind else { return None };
        Some(&self.functions.signatures[i as usize])
    }

    /// Peel array, data pointer and byref descriptors. A function
    /// signature has components but no single element type.
    pub(crate) fn root_element(&self, mut t: TypeId) -> TypeId {
        while let Some(elem) = self.ty(t).element {
            t = elem;
        }
        t
    }

    pub(crate) fn type_components(&self, t: TypeId) -> impl Iterator<Item = TypeId> + '_ {
        let td = self.ty(t);
        td.element.iter().chain(&td.generic_args)
            .chain(self.function_signature(t).into_iter().flat_map(MethodSignature::types))
            .copied()
    }

    fn push_type(&mut self, make: impl FnOnce(TypeId) -> TypeDesc) -> TypeId {
        let id = TypeId(self.types.len() as u32);
        let t = make(id);
        self.types.push(t);
        id
    }

    /// An open type or method parameter has its own identity within its
    /// declaring owner. The reflection cache supplies that owner-specific key.
    pub(crate) fn reflection_parameter(&mut self, name: &str, index: u32, of_method: bool) -> TypeId {
        let kind = TypeKind::GenericParam { index, of_method };
        self.push_type(|id| TypeDesc::blank(id, kind, name.into(), mtf::CONTAINS_GENERIC_VARIABLES))
    }

    /// The instantiation `def<args>` of a generic type definition (created on first use, shared
    /// afterwards). Its methods, fields and statics are its own.
    pub fn instantiate_type(&mut self, def: TypeId, args: &[TypeId]) -> Result<TypeId> {
        if args.is_empty() {
            return Ok(def);
        }
        if let Some(&t) = self.generics.types.get(&(def, args.to_vec())) {
            return Ok(t);
        }
        let d = self.ty(def);
        if d.generic_def.is_some() {
            return Err(format!("{} is already an instantiation", d.name));
        }
        if d.generic_params as usize != args.len() {
            return Err(format!("{} takes {} type arguments, got {}", d.name, d.generic_params, args.len()));
        }
        let arg_names: Vec<String> = args.iter().map(|&a| self.ty(a).name.to_string()).collect();
        let name: Rc<str> = format!("{}<{}>", d.name, arg_names.join(",")).into();
        let (kind, defref, extends, params, before_init) = (d.kind, d.def, d.extends, d.generic_params, d.obj.before_field_init);
        let category = if &*d.name == "System.Nullable`1" { mtf::CATEGORY_NULLABLE } else { d.mt.flags & mtf::CATEGORY_MASK };
        // The three generic encodings share a two-bit field. OR-ing the
        // shared and ordinary forms would report an open definition.
        let form = if args.iter().any(|&a| self.contains_canon(a)) { mtf::SHARED_INST } else { mtf::GENERIC_INST };
        let mut mt_flags = category | form | (d.mt.flags & (mtf::BY_REF_LIKE | mtf::HAS_DEFAULT_CTOR));
        if args.iter().any(|&a| self.ty(a).mt.flags & mtf::CONTAINS_GENERIC_VARIABLES != 0) {
            mt_flags |= mtf::CONTAINS_GENERIC_VARIABLES;
        }
        let id = self.push_type(|id| {
            let mut td = TypeDesc::blank(id, kind, name, mt_flags);
            td.def = defref;
            td.extends = extends;
            td.generic_def = Some(def);
            td.generic_args = args.to_vec();
            td.generic_params = params;
            td.obj.before_field_init = before_init;
            td
        });
        self.generics.types.insert((def, args.to_vec()), id);

        let ga = Rc::new(GenericArgs { class: args.to_vec(), method: Vec::new() });
        let def_methods = self.ty(def).methods.clone();
        let mut methods = Vec::with_capacity(def_methods.len());
        for &m in &def_methods {
            methods.push(self.push_inst_method(m, id, ga.clone()));
        }
        let cctor = self.ty(def).cctor.and_then(|c| def_methods.iter().position(|&m| m == c)).map(|i| methods[i]);

        let def_fields = self.ty(def).fields.clone();
        let mut fields = Vec::with_capacity(def_fields.len());
        for &f in &def_fields {
            fields.push(self.inst_field(f, id, &ga));
        }
        let mut statics = Vec::new();
        for &f in &fields {
            let fd = self.field(f);
            if fd.is_static() && !fd.is_literal() {
                let (asm, ty) = (fd.asm, fd.ty.clone());
                statics.push(self.default_value(asm, &ty));
            }
        }
        let instance_slots = self.ty(def).instance_slots;
        let t = &mut self.types[id.0 as usize];
        t.methods = methods;
        t.fields = fields;
        t.statics = RefCell::new(statics);
        t.set_cctor(cctor);
        t.instance_slots = instance_slots;
        Ok(id)
    }

    /// A descriptor for the definition `def` with `args` substituted in its signature.
    fn push_inst_method(&mut self, def: MethodId, owner: TypeId, args: Rc<GenericArgs>) -> MethodId {
        let id = MethodId(self.methods.len() as u32);
        let d = self.method(def);
        let m = MethodDesc {
            id,
            owner,
            asm: d.asm,
            rid: d.rid,
            name: d.name,
            flags: d.flags,
            impl_flags: d.impl_flags,
            imp: d.imp,
            vslot: d.vslot.clone(),
            inst: Some(MethodInst { def, args }),
            module: d.module.clone(),
            sig: Default::default(),
        };
        self.methods.push(m);
        id
    }

    /// `m` instantiated with the method type arguments `margs` (`m` is a method of a definition
    /// or of an instantiated type; generic methods keep their owner).
    pub fn instantiate_method(&mut self, m: MethodId, margs: &[TypeId]) -> Result<MethodId> {
        if margs.is_empty() {
            return Ok(m);
        }
        let md = self.method(m);
        let arity = md.sig().generic_arity as usize;
        if arity != margs.len() {
            return Err(format!("{} takes {arity} type arguments, got {}", self.method_name(m), margs.len()));
        }
        let owner = md.owner;
        let (def, class) = self.method_inst(m).map(|mi| (mi.def, mi.args.class.clone())).unwrap_or((m, Vec::new()));
        let key = (def, owner, GenericArgs { class, method: margs.to_vec() });
        if let Some(&id) = self.generics.methods.get(&key) {
            return Ok(id);
        }
        let id = self.push_inst_method(def, owner, Rc::new(key.2.clone()));
        self.generics.methods.insert(key, id);
        Ok(id)
    }

    fn inst_field(&mut self, def: FieldId, owner: TypeId, args: &GenericArgs) -> FieldId {
        let d = self.field(def);
        let (asm, rid, name, flags, slot) = (d.asm, d.rid, d.name.clone(), d.flags, d.slot);
        let ty = subst(&d.ty, args);
        let id = FieldId(self.fields.len() as u32);
        self.fields.push(FieldDesc { id, owner, asm, rid, name, flags, ty, slot, offset: 0, store: Store::Ref });
        self.generics.field_def.insert(id, def);
        id
    }

    /// The array, byref or pointer type over `elem` (`kind` is `SzArray`, `Array { rank }`, `ByRef`
    /// or `Pointer`). Arrays are the object model's (`array_type`); byrefs and pointers are
    /// descriptors without a layout.
    pub fn derived_type(&mut self, kind: TypeKind, elem: TypeId) -> Result<TypeId> {
        match kind {
            TypeKind::SzArray => return self.array_type(elem, 0),
            TypeKind::Array { rank } => return self.array_type(elem, rank),
            TypeKind::ByRef | TypeKind::Pointer => {}
            _ => return Err("invalid derived type kind".into()),
        }
        let key = if kind == TypeKind::ByRef { 1 } else { 2 };
        if let Some(&t) = self.generics.derived.get(&(key, elem)) {
            return Ok(t);
        }
        let en = self.ty(elem).name.clone();
        let flags = self.ty(elem).mt.flags & mtf::CONTAINS_GENERIC_VARIABLES;
        let name: Rc<str> = if kind == TypeKind::ByRef { format!("{en}&") } else { format!("{en}*") }.into();
        let id = self.push_type(|id| {
            let mut td = TypeDesc::blank(id, kind, name, flags);
            td.element = Some(elem);
            td
        });
        self.generics.derived.insert((key, elem), id);
        Ok(id)
    }
    /// The zero value of the runtime type `t`: what a fresh local, field or array element holds.
    pub fn default_of_type(&mut self, t: TypeId) -> Value {
        if let Some(p) = self.prim_of_type(t).filter(|_| self.ty(t).kind != TypeKind::Enum) {
            return match p {
                Prim::I8 | Prim::U8 => Value::I8(0),
                Prim::R4 => Value::r4(0.0),
                Prim::R8 => Value::R8(0.0),
                Prim::IntPtr | Prim::UIntPtr => Value::NInt(0),
                _ => Value::i4(0),
            };
        }
        match self.ty(t).kind {
            TypeKind::Enum => {
                let under = self.ty(t).fields.iter().copied().find(|&f| !self.field(f).is_static()).map(|f| self.field(f).ty.clone());
                match under {
                    Some(u) => self.default_value(self.ty(t).def.map_or(crate::metadata::AsmId(0), |d| d.asm), &u),
                    None => Value::i4(0),
                }
            }
            kind if kind.is_address() => Value::Ptr(0),
            _ => Value::Null,
        }
    }
}
