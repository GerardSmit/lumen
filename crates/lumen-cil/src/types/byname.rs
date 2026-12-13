//! Looking members up by name: the runtime's own view of CoreLib types it binds to (delegates,
//! tasks), independent of the layout the object area settles on.

use std::collections::HashMap;

use super::{FieldId, MethodId, TypeId, TypeSystem};
use crate::value::Value;

impl TypeSystem {
    /// The default values of every instance field of `ty` (base fields first, declaration
    /// order), and the index of each by name.
    pub fn instance_fields_by_name(&mut self, ty: TypeId) -> (Vec<Value>, HashMap<String, usize>) {
        let mut chain = vec![ty];
        let mut cur = ty;
        while let Some(b) = self.base_of(cur) {
            chain.push(b);
            cur = b;
        }
        chain.reverse();
        let mut defaults = Vec::new();
        let mut named = HashMap::new();
        for t in chain {
            for f in self.ty(t).fields.clone() {
                let fd = self.field(f);
                if fd.is_static() || fd.is_literal() {
                    continue;
                }
                let (name, asm, sig) = (fd.name.to_string(), fd.asm, fd.ty.clone());
                named.insert(name, defaults.len());
                let d = self.default_value(asm, &sig);
                defaults.push(d);
            }
        }
        (defaults, named)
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

    /// A method of `ty` or its bases named `name` taking `params` parameters (`this` excluded).
    pub fn method_named(&mut self, ty: TypeId, name: &str, params: usize) -> Option<MethodId> {
        let mut cur = Some(ty);
        while let Some(t) = cur {
            if let Some(m) = self.ty(t).methods.iter().copied().find(|&m| {
                let md = self.method(m);
                &*md.name == name && md.sig.params.len() == params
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
