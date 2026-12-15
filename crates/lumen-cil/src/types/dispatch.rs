//! Virtual dispatch: vtables, interface maps (explicit implementations, default interface
//! methods), and the casting rules (class chains, interfaces, array covariance).
//!
//! A virtual method gets a slot (`MethodDesc::vslot`) in its declaring type's vtable; an override
//! (a virtual method without `newslot` whose name and signature match an inherited virtual) takes
//! the inherited slot, a `MethodImpl` entry overrides a named slot. An interface method's `vslot`
//! is its index among the interface's virtual methods; each class has, per interface it
//! implements, the list of methods implementing them (`TypeDesc::interface_map`). Dispatch on a
//! mapped class method then goes through the vtable once more, so a derived override of the
//! method that implements an interface method wins.

use super::method_table::flags;
use super::{CallTarget, MethodId, TypeId, TypeKind, TypeSystem};
use crate::generics::GenericArgs;
use crate::metadata::assembly::Result;
use cildec::{TableId, Token};

const NEW_SLOT: u16 = 0x0100;

impl TypeSystem {
    /// Build the vtable, interface list and interface map of `t` (and what they need).
    pub fn ensure_dispatch(&mut self, t: TypeId) -> Result<()> {
        match self.ty(t).obj.dispatch.get() {
            2 => return Ok(()),
            1 => return Err(format!("cyclic type hierarchy at {}", self.ty(t).name)),
            _ => {}
        }
        self.ty(t).obj.dispatch.set(1);
        let r = self.build_dispatch(t);
        self.ty(t).obj.dispatch.set(if r.is_ok() { 2 } else { 0 });
        r
    }

    fn build_dispatch(&mut self, t: TypeId) -> Result<()> {
        let base = self.base_of(t);
        if let Some(b) = base {
            self.ensure_dispatch(b)?;
        }
        let is_iface = self.ty(t).kind == TypeKind::Interface;
        let def = self.ty(t).def;

        let mut declared: Vec<TypeId> = Vec::new();
        if let Some(d) = def {
            let asm = self.universe.get(d.asm).clone();
            let targs = GenericArgs { class: self.ty(t).generic_args.clone(), method: Vec::new() };
            for &tok in asm.interface_impls(d.rid) {
                if let Ok(i) = self.resolve_type_token(d.asm, tok, &targs) {
                    self.ensure_dispatch(i)?;
                    if !declared.contains(&i) {
                        declared.push(i);
                    }
                }
            }
        }
        if self.ty(t).kind == TypeKind::SzArray {
            for i in self.array_interfaces(t) {
                self.ensure_dispatch(i)?;
                if !declared.contains(&i) {
                    declared.push(i);
                }
            }
        }
        let mut all: Vec<TypeId> = base.map(|b| self.ty(b).obj.all_interfaces.borrow().clone()).unwrap_or_default();
        for &d in &declared {
            for i in self.ty(d).obj.all_interfaces.borrow().clone().into_iter().chain([d]) {
                if !all.contains(&i) {
                    all.push(i);
                }
            }
        }

        let methods = self.ty(t).methods.clone();
        let mut vtable: Vec<MethodId> = base.map(|b| self.ty(b).vtable.clone()).unwrap_or_default();
        let mut iface_slots = 0u32;
        for &m in &methods {
            let md = self.method(m);
            if md.is_static() || !md.is_virtual() {
                continue;
            }
            if is_iface {
                md.vslot.set(Some(iface_slots));
                iface_slots += 1;
                continue;
            }
            let slot = if md.flags & NEW_SLOT == 0 { self.find_inherited_slot(t, &vtable, m) } else { None };
            match slot {
                Some(s) => {
                    vtable[s as usize] = m;
                    self.method(m).vslot.set(Some(s));
                }
                None => {
                    self.method(m).vslot.set(Some(vtable.len() as u32));
                    vtable.push(m);
                }
            }
        }

        let mut explicit: Vec<(MethodId, MethodId)> = Vec::new();
        if let Some(d) = def {
            let asm = self.universe.get(d.asm).clone();
            for &(body, decl) in asm.method_impls(d.rid) {
                let Some((b, dm)) = self.impl_pair(t, d.asm, body, decl) else { continue };
                let owner = self.method(dm).owner;
                if self.ty(owner).kind == TypeKind::Interface {
                    self.ensure_dispatch(owner)?;
                    explicit.push((dm, b));
                } else if let Some(s) = self.method(dm).vslot.get() {
                    if (s as usize) < vtable.len() {
                        vtable[s as usize] = b;
                        if self.method(b).vslot.get().is_none() {
                            self.method(b).vslot.set(Some(s));
                        }
                    }
                }
            }
        }

        let mut map: Vec<(TypeId, Vec<MethodId>)> = Vec::new();
        if !is_iface {
            for &i in &all {
                let inherited = base.and_then(|b| self.ty(b).interface_map.iter().find(|(x, _)| *x == i).map(|(_, v)| v.clone()));
                let entry = match inherited {
                    Some(v) if !declared.contains(&i) => v,
                    _ => self.map_interface(t, i, &all, &explicit, inherited.as_deref())?,
                };
                map.push((i, entry));
            }
        }

        let has_finalizer = vtable.iter().any(|&m| &*self.method(m).name == "Finalize" && &*self.ty(self.method(m).owner).name != "System.Object");
        // CoreLib indexes this vector with an eight-byte stride on every host.
        let iface_mts: Vec<u64> = all.iter().map(|&i| &*self.ty(i).mt as *const super::MethodTable as u64).collect();
        let td = &mut self.types[t.0 as usize];
        td.interfaces = declared;
        *td.obj.all_interfaces.borrow_mut() = all;
        td.vtable = vtable;
        td.interface_map = map;
        td.mt.num_virtuals = td.vtable.len() as u16;
        td.mt.interface_count = iface_mts.len() as u16;
        td.mt.interface_map = if iface_mts.is_empty() { std::ptr::null() } else { Box::leak(iface_mts.into_boxed_slice()).as_ptr().cast() };
        if has_finalizer {
            td.mt.flags |= flags::HAS_FINALIZER;
        }
        Ok(())
    }

    /// The (body, declaration) of a MethodImpl row of 	 (an instantiation applies its type
    /// arguments, and a body on its own definition becomes the instantiation's method).
    fn impl_pair(&mut self, t: TypeId, asm: crate::metadata::AsmId, body: Token, decl: Token) -> Option<(MethodId, MethodId)> {
        let args = GenericArgs { class: self.ty(t).generic_args.clone(), method: Vec::new() };
        let (Ok(CallTarget::Method(b)), Ok(CallTarget::Method(d))) = (self.resolve_callee_in(asm, body, &args), self.resolve_callee_in(asm, decl, &args)) else {
            return None;
        };
        Some((self.instance_method(t, b), self.instance_method(t, d)))
    }

    /// m, a method of the generic definition of instantiation 	, as the instantiation's own method.
    fn instance_method(&self, t: TypeId, m: MethodId) -> MethodId {
        let Some(def) = self.ty(t).generic_def else { return m };
        if self.method(m).owner != def {
            return m;
        }
        self.ty(def).methods.iter().position(|&x| x == m).map_or(m, |i| self.ty(t).methods[i])
    }

    /// The vtable slot an override of `m` in `t` takes: the inherited virtual with the same name
    /// and signature.
    fn find_inherited_slot(&self, t: TypeId, vtable: &[MethodId], m: MethodId) -> Option<u32> {
        let md = self.method(m);
        let _ = t;
        vtable.iter().position(|&e| {
            let ed = self.method(e);
            *ed.name == *md.name && self.sigs_match(md.asm, md.sig(), ed.asm, ed.sig())
        })
        .map(|s| s as u32)
    }

    /// The methods of `t` that implement the virtual methods of interface `i`, in order.
    /// `base_map` is the base class's mapping of `i` when `t` re-declares an interface its base
    /// already implements: the base's explicit implementations still apply.
    fn map_interface(&mut self, t: TypeId, i: TypeId, all: &[TypeId], explicit: &[(MethodId, MethodId)], base_map: Option<&[MethodId]>) -> Result<Vec<MethodId>> {
        let imethods: Vec<MethodId> = self.ty(i).methods.iter().copied().filter(|&m| self.method(m).vslot.get().is_some()).collect();
        let mut out = Vec::with_capacity(imethods.len());
        for (k, im) in imethods.into_iter().enumerate() {
            let target = explicit
                .iter()
                .find(|(d, _)| *d == im)
                .map(|(_, b)| *b)
                .or_else(|| if self.ty(t).kind == TypeKind::SzArray && self.ty(i).generic_args.len() == 1 { self.array_helper_impl(t, im) } else { None })
                .or_else(|| self.find_class_impl(t, im))
                .or_else(|| base_map.and_then(|v| v.get(k).copied()).filter(|&m| m != im))
                .or_else(|| self.find_default_impl(i, im, all))
                .unwrap_or(im);
            if target == im && self.method(im).is_abstract() && std::env::var_os("LUMEN_CIL_DEBUG_DISPATCH").is_some() {
                self.debug_unmapped(t, im);
            }
            out.push(target);
        }
        Ok(out)
    }

    /// The generic collection interfaces a single-dimensional array of `T` implements.
    fn array_interfaces(&mut self, t: TypeId) -> Vec<TypeId> {
        let Some(elem) = self.ty(t).element else { return Vec::new() };
        let mut out = Vec::new();
        for name in ["IList`1", "ICollection`1", "IEnumerable`1", "IReadOnlyList`1", "IReadOnlyCollection`1"] {
            let inst = self.type_named("System.Collections.Generic", name).and_then(|def| self.instantiate_type(def, &[elem]).ok());
            out.extend(inst);
        }
        out
    }

    /// The `System.Array.SZArrayHelper` method, instantiated over the element type, that runs the
    /// interface method `im` on a single-dimensional array of `t`.
    fn array_helper_impl(&mut self, t: TypeId, im: MethodId) -> Option<MethodId> {
        let elem = self.ty(t).element?;
        let helper = match self.type_named("System", "SZArrayHelper") {
            Some(h) => h,
            None => {
                let array = self.type_named("System", "Array")?;
                let def = self.ty(array).def?;
                let rid = self.universe.get(def.asm).nested_type(def.rid, "SZArrayHelper")?;
                self.type_from_def(crate::metadata::DefRef { asm: def.asm, rid }).ok()?
            }
        };
        let name = self.method(im).name;
        let argc = self.method(im).sig().params.len();
        let m = self.ty(helper).methods.iter().copied().find(|&m| *self.method(m).name == *name && self.method(m).sig().params.len() == argc)?;
        if self.method(m).sig().generic_arity > 0 {
            self.instantiate_method(m, &[elem]).ok()
        } else {
            Some(m)
        }
    }

    fn debug_unmapped(&self, t: TypeId, im: MethodId) {
        let imd = self.method(im);
        eprintln!("[unmapped {} in {}: ret {} params {:?}]", self.method_name(im), self.ty(t).name, self.canon(imd.asm, &imd.sig().ret), imd.sig().params.iter().map(|p| self.canon(imd.asm, p)).collect::<Vec<_>>());
        let mut cur = Some(t);
        while let Some(c) = cur {
            for &m in &self.ty(c).methods {
                let md = self.method(m);
                if *md.name == *imd.name {
                    eprintln!("  candidate {} virtual={} static={} ret {} params {:?}", self.method_name(m), md.is_virtual(), md.is_static(), self.canon(md.asm, &md.sig().ret), md.sig().params.iter().map(|p| self.canon(md.asm, p)).collect::<Vec<_>>());
                }
            }
            cur = self.ty(c).base.get();
        }
    }

    /// A public virtual method of `t` or a base class that implements interface method `im`.
    fn find_class_impl(&self, t: TypeId, im: MethodId) -> Option<MethodId> {
        let imd = self.method(im);
        let mut cur = Some(t);
        while let Some(c) = cur {
            for &m in &self.ty(c).methods {
                let md = self.method(m);
                if md.is_virtual() && !md.is_static() && *md.name == *imd.name && self.sigs_match(imd.asm, imd.sig(), md.asm, md.sig()) {
                    return Some(m);
                }
            }
            cur = self.ty(c).base.get();
        }
        None
    }

    /// The most specific default implementation of `im` among the interfaces `all`: `im`'s own
    /// body, or a `MethodImpl` of a sub-interface that overrides it.
    fn find_default_impl(&mut self, i: TypeId, im: MethodId, all: &[TypeId]) -> Option<MethodId> {
        let mut best: Option<(TypeId, MethodId)> = if self.method(im).is_abstract() { None } else { Some((i, im)) };
        for &j in all {
            if j == i || !self.is_assignable(j, i) {
                continue;
            }
            let Some(def) = self.ty(j).def else { continue };
            let asm = self.universe.get(def.asm).clone();
            for &(body, decl) in asm.method_impls(def.rid) {
                let Some((b, d)) = self.impl_pair(j, def.asm, body, decl) else { continue };
                if d == im && best.map_or(true, |(bt, _)| self.is_assignable(j, bt)) {
                    best = Some((j, b));
                }
            }
        }
        best.map(|(_, m)| m)
    }

    /// The method that runs when virtual method `decl` is called on an object of type `obj`.
    pub fn virtual_target(&mut self, obj: TypeId, decl: MethodId) -> Result<MethodId> {
        self.resolve_virtual(obj, decl).map(|(target, _)| target)
    }

    /// Once built, dispatch tables and type IDs are stable for this type system.
    /// Keep method IDs only. The runtime can replace a method's callable value.
    #[inline]
    pub(crate) fn cached_virtual(&self, obj: TypeId, decl: MethodId) -> Option<(MethodId, bool)> {
        self.obj.virtuals.get(decl.0, obj)
    }

    pub(crate) fn resolve_virtual(&mut self, obj: TypeId, decl: MethodId) -> Result<(MethodId, bool)> {
        if let Some(hit) = self.cached_virtual(obj, decl) {
            return Ok(hit);
        }
        let target = self.lookup_virtual(obj, decl)?;
        let unbox = self.is_value_type(self.method(target).owner) && self.is_value_type(obj);
        self.obj.virtuals.insert(decl.0, obj, (target, unbox));
        Ok((target, unbox))
    }

    fn lookup_virtual(&mut self, obj: TypeId, decl: MethodId) -> Result<MethodId> {
        self.ensure_dispatch(obj)?;
        let (owner, slot, name) = {
            let d = self.method(decl);
            (d.owner, d.vslot.get(), d.name)
        };
        let slot = slot.ok_or_else(|| format!("{name} is not virtual"))? as usize;
        if self.ty(owner).kind == TypeKind::Interface {
            // Exact implementations take priority over variant-compatible ones.
            let found = self.ty(obj).interface_map.iter().position(|&(i, _)| i == owner).or_else(|| {
                (0..self.ty(obj).interface_map.len()).find(|&k| {
                    let i = self.ty(obj).interface_map[k].0;
                    self.variant_compatible(i, owner)
                })
            });
            let td = self.ty(obj);
            let Some((_, v)) = found.map(|k| &td.interface_map[k]) else {
                return Err(format!("{} does not implement {}", td.name, self.ty(owner).name));
            };
            let mut m = v[slot];
            if self.ty(self.method(m).owner).kind != TypeKind::Interface {
                if let Some(&o) = self.method(m).vslot.get().and_then(|s| self.ty(obj).vtable.get(s as usize)) {
                    m = o;
                }
            }
            if self.method(m).is_abstract() {
                return Err(format!("no implementation of {} in {}", self.method_name(decl), self.ty(obj).name));
            }
            return Ok(m);
        }
        self.ty(obj).vtable.get(slot).copied().ok_or_else(|| format!("{} has no vtable slot {slot}", self.ty(obj).name))
    }

    // ---- casting ------------------------------------------------------------------------------

    /// Whether a value of type `sub` can be used as `sup` (`isinst`, `castclass`, assignment).
    pub fn is_assignable(&mut self, sub: TypeId, sup: TypeId) -> bool {
        if sub == sup {
            return true;
        }
        if let Some(&r) = self.obj.casts.borrow().get(&(sub, sup)) {
            return r;
        }
        let r = self.assignable_uncached(sub, sup);
        self.obj.casts.borrow_mut().insert((sub, sup), r);
        r
    }

    fn assignable_uncached(&mut self, sub: TypeId, sup: TypeId) -> bool {
        let (sub_kind, sup_kind) = (self.ty(sub).kind, self.ty(sup).kind);
        if matches!(sup_kind, TypeKind::Class) && &*self.ty(sup).name == "System.Object" {
            return !matches!(sub_kind, TypeKind::Pointer | TypeKind::ByRef);
        }
        match sup_kind {
            TypeKind::Interface => {
                if self.ensure_dispatch(sub).is_err() {
                    return false;
                }
                if self.variant_compatible(sub, sup) {
                    return true;
                }
                let all = self.ty(sub).obj.all_interfaces.borrow().clone();
                all.iter().any(|&i| i == sup || self.variant_compatible(i, sup))
            }
            TypeKind::SzArray | TypeKind::Array { .. } => {
                let same_shape = match (sub_kind, sup_kind) {
                    (TypeKind::SzArray, TypeKind::SzArray) => true,
                    (TypeKind::Array { rank: a }, TypeKind::Array { rank: b }) => a == b,
                    _ => false,
                };
                if !same_shape {
                    return false;
                }
                let (Some(se), Some(de)) = (self.ty(sub).element, self.ty(sup).element) else { return false };
                self.array_element_assignable(se, de)
            }
            _ => {
                if sub == sup || self.variant_compatible(sub, sup) {
                    return true;
                }
                let mut cur = self.base_of(sub);
                while let Some(c) = cur {
                    if c == sup || self.variant_compatible(c, sup) {
                        return true;
                    }
                    cur = self.base_of(c);
                }
                false
            }
        }
    }

    fn array_element_assignable(&mut self, se: TypeId, de: TypeId) -> bool {
        if se == de {
            return true;
        }
        let (sv, dv) = (self.is_value_type(se), self.is_value_type(de));
        if !sv && !dv {
            return self.is_assignable(se, de);
        }
        if sv && dv {
            if let (Some(a), Some(b)) = (self.prim_of_type(se), self.prim_of_type(de)) {
                let (sa, sb) = (super::Store::of_prim(a), super::Store::of_prim(b));
                let integral = |s: super::Store| matches!(s, super::Store::I1 | super::Store::U1 | super::Store::I2 | super::Store::U2 | super::Store::I4 | super::Store::I8);
                return sa == sb || (integral(sa) && integral(sb) && sa.size() == sb.size());
            }
        }
        false
    }

    /// The array type a `MethodDefOrRef` member-ref parent names, when it is one.
    pub fn array_parent(&mut self, asm: crate::metadata::AsmId, parent: cildec::Token) -> Option<TypeId> {
        if parent.table() == Some(TableId::TypeSpec) {
            let t = self.type_of_token(asm, parent).ok()?;
            if matches!(self.ty(t).kind, TypeKind::SzArray | TypeKind::Array { .. }) {
                return Some(t);
            }
        }
        None
    }
}
