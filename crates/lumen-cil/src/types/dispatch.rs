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
use crate::metadata::SigType;
use cildec::{TableId, Token};
use std::collections::HashMap;

const NEW_SLOT: u16 = 0x0100;

/// Arguments of a base/interface as written in the receiver's declaration.
/// For example, Base<U,T> on C<T,U> binds !0 to !1 and !1 to !0 even
/// when C is constructed with two identical concrete arguments.
type Bindings = HashMap<TypeId, Vec<String>>;

/// A valid interface map can still have no callable implementation or
/// several competing defaults. Preserve that distinction for managed calls
/// while metadata-only clients continue to receive a diagnostic string.
pub(crate) struct DispatchError {
    pub(crate) exception: Option<&'static str>,
    pub(crate) message: String,
}

impl From<String> for DispatchError {
    fn from(message: String) -> Self {
        Self { exception: None, message }
    }
}

type DispatchResult<T> = std::result::Result<T, DispatchError>;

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

        let mut bindings = Bindings::new();
        if self.ty(t).generic_def.is_some() {
            bindings.insert(t, Vec::new());
        }
        let mut current = t;
        while let (Some(parent), Some(extends)) = (self.ty(current).base.get(), self.ty(current).extends) {
            self.bind_parent(&mut bindings, current, parent, extends);
            current = parent;
        }
        let mut declared: Vec<TypeId> = Vec::new();
        if let Some(d) = def {
            let asm = self.universe.get(d.asm).clone();
            let targs = GenericArgs { class: self.ty(t).generic_args.clone(), method: Vec::new() };
            for &tok in asm.interface_impls(d.rid) {
                if let Ok(i) = self.resolve_type_token(d.asm, tok, &targs) {
                    self.ensure_dispatch(i)?;
                    if !declared.contains(&i) {
                        self.bind_parent(&mut bindings, t, i, tok);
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
        // An override names a declaration on the nearest base that introduced
        // or overrode it. Searching the vtable's *bodies* instead would choose
        // a hidden ancestor after newslot, or lose a declaration replaced by
        // a differently named MethodImpl. Build this index once for types
        // that actually override virtuals, including very large vtables.
        let mut inherited: HashMap<&'static str, Vec<MethodId>> = HashMap::new();
        if !is_iface && methods.iter().any(|&m| {
            let d = self.method(m);
            d.is_virtual() && !d.is_static() && d.flags & NEW_SLOT == 0
        }) {
            let mut cur = base;
            while let Some(c) = cur {
                for &m in &self.ty(c).methods {
                    let d = self.method(m);
                    if d.is_virtual() && !d.is_static() && d.flags & 7 > 1 {
                        inherited.entry(d.name).or_default().push(m);
                    }
                }
                cur = self.ty(c).base.get();
            }
        }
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
            let slot = if md.flags & NEW_SLOT == 0 {
                inherited.get(md.name).and_then(|methods| {
                    methods.iter().find_map(|&candidate| {
                        let d = self.method(candidate);
                        let slot = d.vslot.get()?;
                        self.inherited_match(m, candidate, &bindings).then_some(slot)
                    })
                })
            } else {
                None
            };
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
                    _ => self.map_interface(t, i, &explicit, inherited.as_deref(), &bindings),
                };
                map.push((i, entry));
            }
        }

        let has_finalizer = vtable.iter().any(|&m| self.method(m).name == "Finalize" && &*self.ty(self.method(m).owner).name != "System.Object");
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

    fn bind_parent(&self, bindings: &mut Bindings, child: TypeId, parent: TypeId, token: Token) {
        if token.table() != Some(TableId::TypeSpec) || self.ty(parent).generic_def.is_none() {
            return;
        }
        let Some(def) = self.ty(child).def else { return };
        let Ok(SigType::GenericInst { args, .. }) = self.universe.get(def.asm).type_spec_sig(token.rid()) else { return };
        let vars = bindings.get(&child).map(Vec::as_slice).unwrap_or_default();
        let names = args.iter().map(|arg| self.canon_in(def.asm, arg, vars)).collect();
        bindings.insert(parent, names);
    }

    fn inherited_match(&self, a: MethodId, b: MethodId, bindings: &Bindings) -> bool {
        let (left, right) = (self.method(a), self.method(b));
        let av = bindings.get(&left.owner);
        let bv = bindings.get(&right.owner);
        // A synthesized interface (e.g. on an array) can lack an inheritance
        // TypeSpec. Its closed signatures are the only available context.
        if (left.inst.is_some() && av.is_none()) || (right.inst.is_some() && bv.is_none()) {
            return self.sigs_match(left.asm, left.sig(), right.asm, right.sig());
        }
        self.sigs_match_in(
            left.asm, self.method(self.il_method(a)).sig(), av.map(Vec::as_slice).unwrap_or_default(),
            right.asm, self.method(self.il_method(b)).sig(), bv.map(Vec::as_slice).unwrap_or_default(),
        )
    }

    /// The (body, declaration) of a MethodImpl row of `t` (an instantiation applies its type
    /// arguments, and a body on its own definition becomes the instantiation's method).
    pub(crate) fn impl_pair(&mut self, t: TypeId, asm: crate::metadata::AsmId, body: Token, decl: Token) -> Option<(MethodId, MethodId)> {
        let args = GenericArgs { class: self.ty(t).generic_args.clone(), method: Vec::new() };
        let (Ok(CallTarget::Method(b)), Ok(CallTarget::Method(d))) = (self.resolve_callee_in(asm, body, &args), self.resolve_callee_in(asm, decl, &args)) else {
            return None;
        };
        Some((self.instance_method(t, b), self.instance_method(t, d)))
    }

    /// `m`, a method of the generic definition of `t`, as the instantiation's own method.
    fn instance_method(&self, t: TypeId, m: MethodId) -> MethodId {
        let Some(def) = self.ty(t).generic_def else { return m };
        if self.method(m).owner != def {
            return m;
        }
        self.ty(def).methods.iter().position(|&x| x == m).map_or(m, |i| self.ty(t).methods[i])
    }

    /// The methods of `t` that implement the virtual methods of interface `i`, in order.
    /// `base_map` is the base class's mapping of `i` when `t` re-declares an interface its base
    /// already implements: the base's explicit implementations still apply.
    fn map_interface(&mut self, t: TypeId, i: TypeId, explicit: &[(MethodId, MethodId)], base_map: Option<&[MethodId]>, bindings: &Bindings) -> Vec<MethodId> {
        let imethods: Vec<MethodId> = self.ty(i).methods.iter().copied().filter(|&m| self.method(m).vslot.get().is_some()).collect();
        let mut out = Vec::with_capacity(imethods.len());
        for (k, im) in imethods.into_iter().enumerate() {
            let target = explicit
                .iter()
                .find(|(d, _)| *d == im)
                .map(|(_, b)| *b)
                .or_else(|| if self.ty(t).kind == TypeKind::SzArray && self.ty(i).generic_args.len() == 1 { self.array_helper_impl(t, im) } else { None })
                .or_else(|| self.find_class_impl(t, im, bindings))
                .or_else(|| base_map.and_then(|v| v.get(k).copied()).filter(|&m| m != im))
                // Leave a default body unresolved until the actual receiver
                // is known. A derived class can add a more specific interface.
                .unwrap_or(im);
            out.push(target);
        }
        out
    }

    /// The generic collection interfaces a single-dimensional array of `T` implements.
    fn array_interfaces(&mut self, t: TypeId) -> Vec<TypeId> {
        let Some(elem) = self.ty(t).element else { return Vec::new() };
        if self.ty(elem).kind.is_address() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for name in ["IList`1", "ICollection`1", "IEnumerable`1", "IReadOnlyList`1", "IReadOnlyCollection`1"] {
            let inst = self.type_named("System.Collections.Generic", name).and_then(|def| self.instantiate_type(def, &[elem]).ok());
            out.extend(inst);
        }
        out
    }

    /// An SZ array also implements the collection interfaces for compatible
    /// element types. This is a property of arrays, even for an invariant
    /// interface such as IList<T>. Generic classes still obey normal variance.
    fn interface_compatible(&mut self, object: TypeId, implemented: TypeId, requested: TypeId) -> bool {
        if implemented == requested {
            return true;
        }
        let from = self.ty(implemented);
        let to = self.ty(requested);
        if self.ty(object).kind == TypeKind::SzArray && from.generic_def.is_some() && from.generic_def == to.generic_def {
            if let ([src], [dst]) = (from.generic_args.as_slice(), to.generic_args.as_slice()) {
                let (src, dst) = (*src, *dst);
                return self.parameter_assignable(src, dst);
            }
        }
        self.variant_compatible(implemented, requested)
    }

    /// Instantiate the helper using the requested interface's argument.
    /// For example, an enumerator requested via IEnumerable<object> on a
    /// string[] needs to implement IEnumerator<object>.
    fn array_helper_impl(&mut self, t: TypeId, im: MethodId) -> Option<MethodId> {
        let elem = self.ty(self.method(im).owner).generic_args.first().copied().or(self.ty(t).element)?;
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
    fn find_class_impl(&self, t: TypeId, im: MethodId, bindings: &Bindings) -> Option<MethodId> {
        let imd = self.method(im);
        let mut cur = Some(t);
        while let Some(c) = cur {
            for &m in &self.ty(c).methods {
                let md = self.method(m);
                if md.is_virtual() && !md.is_static() && md.flags & 7 == 6
                    && md.name == imd.name && self.inherited_match(m, im, bindings) {
                    return Some(m);
                }
            }
            cur = self.ty(c).base.get();
        }
        None
    }

    /// Look up the most specific interface body, including re-abstractions.
    /// Two independent overrides are ambiguous unless a more derived
    /// interface overrides both. Interface enumeration order must not decide.
    pub(crate) fn interface_default(&mut self, receiver: TypeId, im: MethodId) -> DispatchResult<Option<MethodId>> {
        let owner = self.method(im).owner;
        let mut all = self.ty(receiver).obj.all_interfaces.borrow().clone();
        if self.ty(receiver).kind == TypeKind::Interface {
            all.push(receiver);
        }
        let mut best = vec![(owner, im)];
        for j in all {
            if j == owner || !self.ty(j).obj.all_interfaces.borrow().contains(&owner) {
                continue;
            }
            let Some(def) = self.ty(j).def else { continue };
            let asm = self.universe.get(def.asm).clone();
            for &(body, decl) in asm.method_impls(def.rid) {
                let Some((b, d)) = self.impl_pair(j, def.asm, body, decl) else { continue };
                if d != im || best.iter().any(|&(k, _)| self.ty(k).obj.all_interfaces.borrow().contains(&j)) {
                    continue;
                }
                best.retain(|&(k, _)| !self.ty(j).obj.all_interfaces.borrow().contains(&k));
                best.push((j, b));
                break;
            }
        }
        let [(_, body)] = best.as_slice() else {
            return Err(DispatchError {
                exception: Some("System.Runtime.AmbiguousImplementationException"),
                message: format!("ambiguous implementation of {} on {}", self.method_name(im), self.ty(receiver).name),
            });
        };
        Ok((!self.method(*body).is_abstract()).then_some(*body))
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
        self.checked_virtual(obj, decl).map_err(|failure| failure.message)
    }

    pub(crate) fn checked_virtual(&mut self, obj: TypeId, decl: MethodId) -> DispatchResult<(MethodId, bool)> {
        if let Some(hit) = self.cached_virtual(obj, decl) {
            return Ok(hit);
        }
        let target = self.lookup_virtual(obj, decl)?;
        let unbox = self.is_value_type(self.method(target).owner) && self.is_value_type(obj);
        self.obj.virtuals.insert(decl.0, obj, (target, unbox));
        Ok((target, unbox))
    }

    fn lookup_virtual(&mut self, obj: TypeId, decl: MethodId) -> DispatchResult<MethodId> {
        // MethodSpecs are allocated independently of the vtable, sometimes
        // before any dispatch tables exist. Resolve the slot on the open
        // method of the exact declaring type first. Apply method arguments
        // to the selected body, keeping its own declaring type arguments.
        if let Some(inst) = self.method_inst(decl).filter(|mi| !mi.args.method.is_empty()) {
            let form = self.method_on_type(self.method(decl).owner, inst.def)
                .ok_or_else(|| format!("no virtual declaration for {}", self.method_name(decl)))?;
            let args = inst.args.clone();
            let target = self.lookup_virtual(obj, form)?;
            return self.instantiate_method(target, &args.method).map_err(Into::into);
        }
        self.ensure_dispatch(obj)?;
        // A variant-compatible interface may never have been listed by the
        // concrete type. Its own method slots still have to be assigned.
        self.ensure_dispatch(self.method(decl).owner)?;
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
                    self.interface_compatible(obj, i, owner)
                })
            });
            let td = self.ty(obj);
            let Some((implemented, v)) = found.map(|k| &td.interface_map[k]) else {
                return Err(format!("{} does not implement {}", td.name, self.ty(owner).name).into());
            };
            if td.kind == TypeKind::SzArray && *implemented != owner {
                return self.array_helper_impl(obj, decl)
                    .ok_or_else(|| format!("no array implementation of {}", self.method_name(decl)).into());
            }
            let m = *v.get(slot).ok_or_else(|| format!("{} has no interface slot {slot}", td.name))?;
            let target = if self.ty(self.method(m).owner).kind == TypeKind::Interface {
                self.interface_default(obj, m)?
            } else {
                let body = self.method(m).vslot.get().and_then(|s| self.ty(obj).vtable.get(s as usize)).copied().unwrap_or(m);
                (!self.method(body).is_abstract()).then_some(body)
            };
            return target.ok_or_else(|| {
                if std::env::var_os("LUMEN_CIL_DEBUG_DISPATCH").is_some() {
                    self.debug_unmapped(obj, m);
                }
                DispatchError {
                    exception: Some("System.EntryPointNotFoundException"),
                    message: format!("no implementation of {} in {}", self.method_name(decl), self.ty(obj).name),
                }
            });
        }
        self.ty(obj).vtable.get(slot).copied().ok_or_else(|| format!("{} has no vtable slot {slot}", self.ty(obj).name).into())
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

    /// Reflection accepts a value of T for a Nullable<T> parameter. Keep
    /// that conversion out of the cast cache and out of element covariance.
    pub(crate) fn type_assignable(&mut self, sub: TypeId, sup: TypeId) -> bool {
        (self.is_nullable(sup) && self.ty(sup).generic_args.as_slice() == [sub])
            || self.is_assignable(sub, sup)
    }

    fn assignable_uncached(&mut self, sub: TypeId, sup: TypeId) -> bool {
        let (sub_kind, sup_kind) = (self.ty(sub).kind, self.ty(sup).kind);
        if matches!(sub_kind, TypeKind::GenericParam { .. }) {
            return self.variable_assignable(sub, sup).unwrap_or(false);
        }
        if matches!(sup_kind, TypeKind::Class) && &*self.ty(sup).name == "System.Object" {
            return !sub_kind.is_address();
        }
        match sup_kind {
            TypeKind::Pointer | TypeKind::ByRef if sub_kind == sup_kind => {
                let (Some(se), Some(de)) = (self.ty(sub).element, self.ty(sup).element) else { return false };
                self.parameter_assignable(se, de)
            }
            TypeKind::Interface => {
                if self.ensure_dispatch(sub).is_err() {
                    return false;
                }
                if self.variant_compatible(sub, sup) {
                    return true;
                }
                let all = self.ty(sub).obj.all_interfaces.borrow().clone();
                all.iter().any(|&i| self.interface_compatible(sub, i, sup))
            }
            TypeKind::SzArray | TypeKind::Array { .. } => {
                let same_shape = match (sub_kind, sup_kind) {
                    (TypeKind::SzArray, TypeKind::SzArray) => true,
                    (TypeKind::SzArray, TypeKind::Array { rank: 1 }) => true,
                    (TypeKind::Array { rank: a }, TypeKind::Array { rank: b }) => a == b,
                    _ => false,
                };
                if !same_shape {
                    return false;
                }
                let (Some(se), Some(de)) = (self.ty(sub).element, self.ty(sup).element) else { return false };
                self.parameter_assignable(se, de)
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

    fn parameter_assignable(&mut self, se: TypeId, de: TypeId) -> bool {
        if se == de {
            return true;
        }
        // The same element rule applies to arrays, byrefs and pointers.
        // Only reference elements are covariant. In particular byte**
        // and sbyte** have distinct pointer elements even though byte*
        // and sbyte* accept the same primitive storage.
        if self.reference_element(se) {
            return self.is_assignable(se, de);
        }
        if self.is_value_type(se) && self.is_value_type(de) {
            if let (Some(a), Some(b)) = (self.prim_of_type(se), self.prim_of_type(de)) {
                // Normalize only signed/unsigned pairs. Storage width alone
                // would also mix bool with byte, and char with ushort.
                use super::Prim;
                let signed = |p| match p {
                    Prim::U1 => Prim::I1,
                    Prim::U2 => Prim::I2,
                    Prim::U4 => Prim::I4,
                    Prim::U8 => Prim::I8,
                    Prim::UIntPtr => Prim::IntPtr,
                    other => other,
                };
                return signed(a) == signed(b);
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
