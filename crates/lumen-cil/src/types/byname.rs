//! Looking members up by name: the runtime's own view of CoreLib types it binds to (delegates,
//! tasks), independent of the layout the object area settles on.

use std::collections::HashMap;

use super::{FieldId, MethodId, TypeId, TypeSystem};

impl TypeSystem {
    /// The access word ([`field_aux`](crate::objects::field_aux)) of every instance field of
    /// `ty` by name; a derived field hides a base one of the same name.
    pub fn instance_field_auxes(&mut self, ty: TypeId) -> Result<HashMap<String, u32>, String> {
        self.ensure_layout(ty)?;
        let mut chain = vec![ty];
        let mut cur = ty;
        while let Some(b) = self.base_of(cur) {
            chain.push(b);
            cur = b;
        }
        chain.reverse();
        let mut named = HashMap::new();
        for t in chain {
            for f in self.ty(t).fields.clone() {
                let fd = self.field(f);
                if fd.is_static() || fd.is_literal() {
                    continue;
                }
                let aux = crate::objects::field_aux(8 + fd.offset, fd.store, false).ok_or("field offset out of range")?;
                named.insert(fd.name.to_string(), aux);
            }
        }
        Ok(named)
    }
    /// The type `namespace.name` of the framework core library (or of any loaded assembly).
    pub fn type_named(&mut self, namespace: &str, name: &str) -> Option<TypeId> {
        for core in ["System.Private.CoreLib", "System.Runtime"] {
            if let Some(asm) = self.universe.assembly_named(core) {
                if let Some(d) = self.universe.find_in(asm, namespace, name) {
                    return self.type_from_def(d).ok();
                }
            }
        }
        None
    }

    /// Whether type `t` (or its generic definition) carries a custom attribute whose type is
    /// named `attribute` (`System.FlagsAttribute`).
    pub fn type_has_attribute(&self, t: TypeId, attribute: &str) -> bool {
        let Some(def) = self.ty(t).generic_def.map_or(self.ty(t).def, |d| self.ty(d).def) else { return false };
        let asm = self.universe.get(def.asm);
        asm.attribute_constructors(cildec::Token::new(cildec::TableId::TypeDef, def.rid)).into_iter().any(|ctor| {
            if ctor.table() != Some(cildec::TableId::MemberRef) {
                return false;
            }
            asm.member_ref(ctor.rid()).ok().and_then(|info| self.token_type_name(def.asm, info.parent)).is_some_and(|n| n == attribute)
        })
    }

    /// Whether field `f` carries a custom attribute whose type is named `attribute`.
    pub fn field_has_attribute(&self, f: FieldId, attribute: &str) -> bool {
        let fd = self.field(f);
        let asm = self.universe.get(fd.asm);
        asm.attribute_types(cildec::Token::new(cildec::TableId::Field, fd.rid)).into_iter().any(|t| self.token_type_name(fd.asm, t).is_some_and(|n| n == attribute))
    }

    /// Whether method `m` carries a custom attribute whose type is named `attribute`.
    pub fn method_has_attribute(&self, m: MethodId, attribute: &str) -> bool {
        let md = self.method(m);
        let asm = self.universe.get(md.asm);
        asm.attribute_constructors(cildec::Token::new(cildec::TableId::MethodDef, md.rid)).into_iter().any(|ctor| {
            if ctor.table() != Some(cildec::TableId::MemberRef) {
                return false;
            }
            asm.member_ref(ctor.rid()).ok().and_then(|info| self.token_type_name(md.asm, info.parent)).is_some_and(|n| n == attribute)
        })
    }

    /// A method of `ty` or its bases named `name` taking `params` parameters (`this` excluded).
    pub fn method_named(&mut self, ty: TypeId, name: &str, params: usize) -> Option<MethodId> {
        let mut cur = Some(ty);
        while let Some(t) = cur {
            if let Some(m) = self.ty(t).methods.iter().copied().find(|&m| {
                let md = self.method(m);
                &*md.name == name && md.sig().params.len() == params
            }) {
                return Some(m);
            }
            cur = self.base_of(t);
        }
        None
    }

    /// A static field of `ty` named `name`.
    pub fn static_field_named(&self, ty: TypeId, name: &str) -> Option<FieldId> {
        self.ty(ty).fields.iter().copied().find(|&f| {
            let fd = self.field(f);
            fd.is_static() && &*fd.name == name
        })
    }
}
