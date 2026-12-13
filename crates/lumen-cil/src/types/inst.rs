//! Instantiated generic types, methods and fields, and derived types (arrays, byrefs, pointers).
//!
//! An instantiation is a descriptor of its own: `List<int>` and `List<string>` have separate
//! statics, `.cctor` state and method tables, the way CoreCLR's instantiated method tables do.
//! Their method and field descriptors are clones of the definition's with the generic parameters
//! substituted in the signature (`SigType::Type`); the IL is shared per canonical form (see
//! `crate::generics`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::{FieldDesc, FieldId, InitState, MethodDesc, MethodId, MethodTable, Prim, TypeDesc, TypeId, TypeKind, TypeSystem};
use crate::generics::{subst, subst_method_sig, GenericArgs, MethodInst};
use crate::metadata::assembly::Result;
use crate::types::method_table::flags as mtf;
use crate::value::Value;

impl TypeSystem {
    fn push_type(&mut self, make: impl FnOnce(TypeId) -> TypeDesc) -> TypeId {
        let id = TypeId(self.types.len() as u32);
        let t = make(id);
        self.types.push(t);
        id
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
        let (kind, defref, extends, params) = (d.kind, d.def, d.extends, d.generic_params);
        let mt_flags = (d.mt.flags & mtf::CATEGORY_MASK) | mtf::GENERIC_INST;
        let base_size = d.mt.base_size;
        let id = self.push_type(|id| TypeDesc {
            mt: MethodTable::new(id.0, mt_flags, base_size),
            id,
            kind,
            name,
            def: defref,
            extends,
            base: Cell::new(None),
            interfaces: Vec::new(),
            element: None,
            generic_def: Some(def),
            generic_args: args.to_vec(),
            generic_params: params,
            methods: Vec::new(),
            fields: Vec::new(),
            instance_slots: 0,
            vtable: Vec::new(),
            interface_map: Vec::new(),
            statics: RefCell::new(Vec::new()),
            cctor: None,
            init: Cell::new(InitState::Done),
        });
        self.generics.types.insert((def, args.to_vec()), id);

        let ga = GenericArgs { class: args.to_vec(), method: Vec::new() };
        let def_methods = self.ty(def).methods.clone();
        let mut methods = Vec::with_capacity(def_methods.len());
        for &m in &def_methods {
            methods.push(self.inst_method(m, id, &ga));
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
        t.cctor = cctor;
        t.instance_slots = instance_slots;
        t.init = Cell::new(if cctor.is_some() { InitState::Pending } else { InitState::Done });
        if args.iter().any(|&a| self.contains_canon(a)) {
            self.types[id.0 as usize].mt.flags |= mtf::SHARED_INST;
        }
        Ok(id)
    }

    fn inst_method(&mut self, def: MethodId, owner: TypeId, args: &GenericArgs) -> MethodId {
        let (base, class) = match self.generics.method_inst.get(&def) {
            Some(mi) => (mi.def, mi.args.class.clone()),
            None => (def, args.class.clone()),
        };
        let full = GenericArgs { class, method: args.method.clone() };
        if let Some(&m) = self.generics.methods.get(&(base, owner, full.clone())) {
            return m;
        }
        let d = self.method(base);
        let (asm, rid, name, flags, impl_flags, imp, vslot) = (d.asm, d.rid, d.name.clone(), d.flags, d.impl_flags, d.imp, d.vslot.get());
        let sig = Rc::new(subst_method_sig(&d.sig, &full));
        let id = MethodId(self.methods.len() as u32);
        self.methods.push(MethodDesc { id, owner, asm, rid, name, flags, impl_flags, sig, imp, vslot: Cell::new(vslot) });
        self.generics.methods.insert((base, owner, full.clone()), id);
        self.generics.method_inst.insert(id, MethodInst { def: base, args: full });
        id
    }

    /// `m` instantiated with the method type arguments `margs` (`m` is a method of a definition
    /// or of an instantiated type; generic methods keep their owner).
    pub fn instantiate_method(&mut self, m: MethodId, margs: &[TypeId]) -> Result<MethodId> {
        if margs.is_empty() {
            return Ok(m);
        }
        let md = self.method(m);
        let arity = md.sig.generic_arity as usize;
        if arity != margs.len() {
            return Err(format!("{} takes {arity} type arguments, got {}", self.method_name(m), margs.len()));
        }
        let owner = md.owner;
        let class = self.generics.method_inst.get(&m).map(|mi| mi.args.class.clone()).unwrap_or_default();
        Ok(self.inst_method(m, owner, &GenericArgs { class, method: margs.to_vec() }))
    }

    fn inst_field(&mut self, def: FieldId, owner: TypeId, args: &GenericArgs) -> FieldId {
        let d = self.field(def);
        let (asm, rid, name, flags, slot) = (d.asm, d.rid, d.name.clone(), d.flags, d.slot);
        let ty = subst(&d.ty, args);
        let id = FieldId(self.fields.len() as u32);
        self.fields.push(FieldDesc { id, owner, asm, rid, name, flags, ty, slot });
        self.generics.field_def.insert(id, def);
        id
    }

    /// The array, byref or pointer type over `elem` (`kind` is `SzArray`, `Array { rank }`, `ByRef`
    /// or `Pointer`).
    pub fn derived_type(&mut self, kind: TypeKind, elem: TypeId) -> TypeId {
        if let Some(&t) = self.generics.derived.get(&(kind_key(kind), elem)) {
            return t;
        }
        let en = self.ty(elem).name.clone();
        let name: Rc<str> = match kind {
            TypeKind::SzArray => format!("{en}[]"),
            TypeKind::Array { rank } => format!("{en}[{}]", ",".repeat(rank.saturating_sub(1) as usize)),
            TypeKind::ByRef => format!("{en}&"),
            _ => format!("{en}*"),
        }
        .into();
        let flags = match kind {
            TypeKind::SzArray | TypeKind::Array { .. } => mtf::CATEGORY_ARRAY,
            _ => 0,
        };
        let id = self.push_type(|id| TypeDesc {
            mt: MethodTable::new(id.0, flags, crate::types::method_table::MIN_OBJECT_SIZE),
            id,
            kind,
            name,
            def: None,
            extends: None,
            base: Cell::new(None),
            interfaces: Vec::new(),
            element: Some(elem),
            generic_def: None,
            generic_args: Vec::new(),
            generic_params: 0,
            methods: Vec::new(),
            fields: Vec::new(),
            instance_slots: 0,
            vtable: Vec::new(),
            interface_map: Vec::new(),
            statics: RefCell::new(Vec::new()),
            cctor: None,
            init: Cell::new(InitState::Done),
        });
        self.generics.derived.insert((kind_key(kind), elem), id);
        if matches!(kind, TypeKind::SzArray | TypeKind::Array { .. }) {
            if let Ok(array) = self.well_known("System", "Array") {
                self.ty(id).base.set(Some(array));
            }
        }
        id
    }

    /// The zero value of the runtime type `t`: what a fresh local, field or array element holds.
    pub fn default_of_type(&mut self, t: TypeId) -> Value {
        match self.ty(t).kind {
            TypeKind::Primitive(p) => match p {
                Prim::I8 | Prim::U8 => Value::I8(0),
                Prim::R4 => Value::r4(0.0),
                Prim::R8 => Value::R8(0.0),
                Prim::IntPtr | Prim::UIntPtr => Value::NInt(0),
                _ => Value::i4(0),
            },
            TypeKind::Enum => {
                let under = self.ty(t).fields.iter().copied().find(|&f| !self.field(f).is_static()).map(|f| self.field(f).ty.clone());
                match under {
                    Some(u) => self.default_value(self.ty(t).def.map_or(crate::metadata::AsmId(0), |d| d.asm), &u),
                    None => Value::i4(0),
                }
            }
            TypeKind::Pointer | TypeKind::ByRef => Value::Ptr(0),
            _ => Value::Null,
        }
    }
}

fn kind_key(kind: TypeKind) -> u32 {
    match kind {
        TypeKind::SzArray => 0,
        TypeKind::ByRef => 1,
        TypeKind::Pointer => 2,
        TypeKind::Array { rank } => 16 + rank,
        _ => u32::MAX,
    }
}
