//! Which method implements a declaration for a given type: constrained calls on generic
//! receivers, static abstract interface members and generic virtual methods.

use std::collections::HashMap;

use super::GenericArgs;
use crate::types::{CallTarget, MethodId, MethodImpl, TypeId, TypeSystem};

/// `NewSlot`: the method starts a new vtable slot instead of overriding.
const NEW_SLOT: u16 = 0x0100;

#[derive(Default)]
pub struct ImplCache {
    map: HashMap<(TypeId, MethodId), Option<MethodId>>,
}

impl TypeSystem {
    /// The parameter and return types of `m` with its method type parameters bound to `margs`
    /// (class parameters are already substituted in an instantiation's descriptors).
    pub fn sig_types(&mut self, m: MethodId, margs: &[TypeId]) -> Option<(Vec<TypeId>, TypeId)> {
        let md = self.method(m);
        let (asm, sig) = (md.asm, md.sig.clone());
        let ctx = GenericArgs { class: Vec::new(), method: margs.to_vec() };
        let params = sig.params.iter().map(|p| self.type_of_sig_in(asm, p, &ctx)).collect::<Result<Vec<_>, _>>().ok()?;
        let ret = self.type_of_sig_in(asm, &sig.ret, &ctx).ok()?;
        Some((params, ret))
    }

    fn margs_of(&self, m: MethodId) -> Vec<TypeId> {
        self.generics.method_inst.get(&m).map(|mi| mi.args.method.clone()).unwrap_or_default()
    }

    /// The descriptor of definition method `def_method` on the (possibly instantiated) type `t`.
    pub fn method_on_type(&mut self, t: TypeId, def_method: MethodId) -> Option<MethodId> {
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

    /// The method of `t` (or its bases) that implements `decl`: an explicit `MethodImpl`, else a
    /// method of the same name and signature, else `decl` itself when it has a default body.
    /// `decl` is exact (an interface instantiation's method, or a base class method), possibly
    /// instantiated over method type arguments.
    pub fn resolve_implementation(&mut self, t: TypeId, decl: MethodId) -> Option<MethodId> {
        if let Some(r) = self.generics.impls.map.get(&(t, decl)) {
            return *r;
        }
        let r = self.resolve_implementation_uncached(t, decl);
        self.generics.impls.map.insert((t, decl), r);
        r
    }

    fn resolve_implementation_uncached(&mut self, t: TypeId, decl: MethodId) -> Option<MethodId> {
        let margs = self.margs_of(decl);
        let mut chain = Vec::new();
        let mut c = Some(t);
        while let Some(x) = c {
            chain.push(x);
            c = self.base_of(x);
        }
        for &x in &chain {
            if let Some(m) = self.explicit_impl(x, decl, &margs) {
                return Some(m);
            }
        }
        let is_interface = self.ty(self.method(decl).owner).kind == crate::types::TypeKind::Interface;
        let decl_owner = self.method(decl).owner;
        let (dparams, dret) = self.sig_types(decl, &margs)?;
        let (dname, dstatic) = (self.method(decl).name.clone(), self.method(decl).is_static());
        for &x in &chain {
            if !is_interface && x == decl_owner {
                return Some(decl);
            }
            let cands = self.ty(x).methods.clone();
            for cand in cands {
                let cd = self.method(cand);
                if *cd.name != *dname || cd.is_static() != dstatic || cd.is_abstract() && x != decl_owner || cd.sig.generic_arity as usize != margs.len() {
                    continue;
                }
                if !is_interface && !cd.is_static() && (!cd.is_virtual() || cd.flags & NEW_SLOT != 0) {
                    continue;
                }
                if self.sig_types(cand, &margs).is_some_and(|(p, r)| p == dparams && r == dret) {
                    return if margs.is_empty() { Some(cand) } else { self.instantiate_method(cand, &margs).ok() };
                }
            }
        }
        let d = self.method(decl);
        (d.imp == MethodImpl::Il && !d.is_abstract()).then_some(decl)
    }

    /// `decl` before its method type arguments were applied (a `MethodImpl` row names that form).
    fn uninstantiated(&self, decl: MethodId) -> MethodId {
        let Some(mi) = self.generics.method_inst.get(&decl) else { return decl };
        if mi.args.method.is_empty() {
            return decl;
        }
        let key = (mi.def, self.method(decl).owner, GenericArgs { class: mi.args.class.clone(), method: Vec::new() });
        self.generics.methods.get(&key).copied().unwrap_or(decl)
    }

    fn explicit_impl(&mut self, x: TypeId, decl: MethodId, margs: &[TypeId]) -> Option<MethodId> {
        let d = self.ty(x).def?;
        let asm = self.universe.get(d.asm).clone();
        let ctx = GenericArgs { class: self.ty(x).generic_args.clone(), method: margs.to_vec() };
        let generic_form = self.uninstantiated(decl);
        for &(body, declaration) in asm.method_impls(d.rid) {
            let Ok(CallTarget::Method(m)) = self.resolve_callee_in(d.asm, declaration, &ctx) else { continue };
            if m != decl && m != generic_form {
                continue;
            }
            let Ok(CallTarget::Method(b)) = self.resolve_callee_in(d.asm, body, &ctx) else { continue };
            let on = self.method_on_type(x, b).unwrap_or(b);
            return if margs.is_empty() { Some(on) } else { self.instantiate_method(on, margs).ok() };
        }
        None
    }
}
