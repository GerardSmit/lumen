//! Looking members up by name: the runtime's own view of CoreLib types it binds to (delegates,
//! tasks), independent of the layout the object area settles on.

use std::collections::HashMap;

use cildec::{TableId, Token};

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

    fn type_definition(&self, t: TypeId) -> Option<crate::metadata::DefRef> {
        self.ty(self.ty(t).generic_def.unwrap_or(t)).def
    }

    pub(crate) fn has_attribute(&self, asm: crate::metadata::AsmId, token: Token, attribute: &str) -> bool {
        let assembly = self.universe.get(asm);
        assembly.attribute_constructors(token).into_iter().any(|ctor| {
            assembly.attribute_type(ctor).and_then(|ty| self.token_type_name(asm, ty)).as_deref() == Some(attribute)
        })
    }

    #[cfg(feature = "interop")]
    pub(crate) fn type_attribute_blob(&self, t: TypeId, attribute: &str) -> Option<Vec<u8>> {
        let def = self.type_definition(t)?;
        let assembly = self.universe.get(def.asm);
        assembly.attribute_blobs(Token::new(TableId::TypeDef, def.rid)).into_iter().find_map(|(ctor, blob)| {
            let ty = assembly.attribute_type(ctor)?;
            (self.token_type_name(def.asm, ty)?.as_str() == attribute).then_some(blob)
        })
    }

    /// External and locally declared attributes can use MemberRef and
    /// MethodDef constructors respectively. Both identify the same way.
    pub fn type_has_attribute(&self, t: TypeId, attribute: &str) -> bool {
        self.type_definition(t).is_some_and(|def| {
            self.has_attribute(def.asm, Token::new(TableId::TypeDef, def.rid), attribute)
        })
    }

    pub fn field_has_attribute(&self, f: FieldId, attribute: &str) -> bool {
        let fd = self.field(f);
        self.has_attribute(fd.asm, Token::new(TableId::Field, fd.rid), attribute)
    }

    pub fn method_has_attribute(&self, m: MethodId, attribute: &str) -> bool {
        let md = self.method(m);
        self.has_attribute(md.asm, Token::new(TableId::MethodDef, md.rid), attribute)
    }

    /// A method of `ty` or its bases named `name` taking `params` parameters (`this` excluded).
    pub fn method_named(&mut self, ty: TypeId, name: &str, params: usize) -> Option<MethodId> {
        let mut cur = Some(ty);
        while let Some(t) = cur {
            if let Some(m) = self.ty(t).methods.iter().copied().find(|&m| {
                let md = self.method(m);
                md.name == name && md.sig().params.len() == params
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
