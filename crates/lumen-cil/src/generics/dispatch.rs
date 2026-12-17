//! Which method implements a declaration for a given type: constrained calls on generic
//! receivers, static abstract interface members and generic virtual methods.

use std::collections::HashMap;

use super::GenericArgs;
use crate::types::{MethodId, TypeId, TypeKind, TypeSystem};

#[derive(Default)]
pub struct ImplCache {
    map: HashMap<(TypeId, MethodId), Option<MethodId>>,
}

impl TypeSystem {
    /// The parameter and return types of `m` with its method type parameters bound to `margs`
    /// (class parameters are already substituted in an instantiation's descriptors).
    pub fn sig_types(&mut self, m: MethodId, margs: &[TypeId]) -> Option<(Vec<TypeId>, TypeId)> {
        let md = self.method(m);
        let (asm, sig) = (md.asm, md.sig().clone());
        let ctx = GenericArgs { class: Vec::new(), method: margs.to_vec() };
        let params = sig.params.iter().map(|p| self.type_of_sig_in(asm, p, &ctx)).collect::<Result<Vec<_>, _>>().ok()?;
        let ret = self.type_of_sig_in(asm, &sig.ret, &ctx).ok()?;
        Some((params, ret))
    }

    fn margs_of(&self, m: MethodId) -> Vec<TypeId> {
        self.method_inst(m).map(|mi| mi.args.method.clone()).unwrap_or_default()
    }

    /// The descriptor of definition method `def_method` on the (possibly instantiated) type `t`.
    pub fn method_on_type(&self, t: TypeId, def_method: MethodId) -> Option<MethodId> {
        let owner = self.method(def_method).owner;
        if owner == t {
            return Some(def_method);
        }
        let def = self.ty(t).generic_def?;
        if def != owner {
            return None;
        }
        let i = self.ty(def).methods.iter().position(|&m| m == def_method)?;
        Some(self.ty(t).methods[i])
    }

    /// Resolve a virtual declaration on an exact receiver, then apply any
    /// method type arguments to the selected implementation.
    pub fn resolve_implementation(&mut self, t: TypeId, decl: MethodId) -> Option<MethodId> {
        let d = self.method(decl);
        if !d.is_virtual() {
            return (!d.is_abstract()).then_some(decl);
        }
        // Constrained calls, virtual delegates and direct callvirt must use
        // the same instance slots, even for generic method instantiations.
        if !d.is_static() {
            return self.virtual_target(t, decl).ok();
        }
        if let Some(r) = self.generics.impls.map.get(&(t, decl)) {
            return *r;
        }
        let r = self.resolve_static_interface(t, decl);
        self.generics.impls.map.insert((t, decl), r);
        r
    }

    /// Static interface implementations are named by MethodImpl rows, even
    /// for implicit C# implementations. A static method on a derived class
    /// with the same name and signature does not replace an inherited slot.
    fn resolve_static_interface(&mut self, t: TypeId, decl: MethodId) -> Option<MethodId> {
        let owner = self.method(decl).owner;
        if self.ty(owner).kind != TypeKind::Interface {
            return None;
        }
        self.ensure_dispatch(t).ok()?;
        let def = self.il_method(decl);
        let mut interfaces = self.ty(t).obj.all_interfaces.borrow().clone();
        if self.ty(t).kind == TypeKind::Interface {
            interfaces.push(t);
        }
        // An exact interface takes priority over variance matches.
        let mut forms = Vec::new();
        if interfaces.contains(&owner) {
            forms.push(self.method_on_type(owner, def)?);
        }
        for i in interfaces {
            if i != owner && self.variant_compatible(i, owner) {
                forms.push(self.method_on_type(i, def)?);
            }
        }
        let mut c = Some(t);
        while let Some(x) = c {
            if let Some(d) = self.ty(x).def {
                let asm = self.universe.get(d.asm).clone();
                for &form in &forms {
                    for &(body, declaration) in asm.method_impls(d.rid) {
                        let Some((b, m)) = self.impl_pair(x, d.asm, body, declaration) else { continue };
                        if m == form && self.method(b).is_static() && !self.method(b).is_abstract() {
                            return self.instantiate_method(b, &self.margs_of(decl)).ok();
                        }
                    }
                }
            }
            c = self.base_of(x);
        }
        for form in forms {
            if let Some(body) = self.interface_default(t, form).ok()? {
                return self.instantiate_method(body, &self.margs_of(decl)).ok();
            }
        }
        None
    }
}
