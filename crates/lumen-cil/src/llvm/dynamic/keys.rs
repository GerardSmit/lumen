//! Keys that compare by an equality of their own: the roles of user classes that override `Equals` and
//! `GetHashCode`, and the `IEqualityComparer<T>` a collection or query was given.
use super::tx::Tx;
use super::Gen;
use crate::types::{MethodId, MethodImpl, TypeId, TypeKind};
use lumen_vm::aot_abi::dynamic::Intrinsic as I;
use lumen_vm::ir::{Args, Const, FuncId, Op, Results};

pub(super) const KEY_HASH_HOOK: &str = "$hash";
pub(super) const KEY_EQ_HOOK: &str = "$keyeq";

/// The framework collections the library holds in its own tables.
pub(super) fn library_held(name: &str) -> bool {
    let outer = name.split('+').next().unwrap_or(name);
    matches!(
        super::tx::open_name(outer),
        "System.Collections.Generic.List`1" | "System.Collections.Generic.Dictionary`2" | "System.Collections.Generic.HashSet`1"
            | "System.Collections.Generic.Stack`1" | "System.Collections.Generic.Queue`1" | "System.Collections.Generic.KeyValuePair`2"
            | "System.SZGenericArrayEnumerator`1"
    )
}

/// Framework classes whose bodies are compiled from their IL, the others being held by the library.
pub(super) fn from_il(name: &str) -> bool {
    let outer = name.split('+').next().unwrap_or(name);
    let held = matches!(
        outer,
        "System.Collections.Generic.List`1" | "System.Collections.Generic.Dictionary`2" | "System.Collections.Generic.HashSet`1"
            | "System.Collections.Generic.Stack`1" | "System.Collections.Generic.Queue`1" | "System.Collections.Generic.KeyValuePair`2"
    );
    !held && (outer.starts_with("System.Collections.") || outer.starts_with("System.") && (outer.ends_with("Comparer") || outer.ends_with("Comparer`1")))
}

impl<'r> Gen<'r> {
    /// The body `t` runs for the virtual `decl`, when the program wrote it.
    fn compiled_target(&mut self, t: TypeId, decl: MethodId) -> Option<MethodId> {
        let (target, _) = self.rt.ts.resolve_virtual(t, decl).ok()?;
        let md = self.rt.ts.method(target);
        (!md.is_abstract() && md.imp == MethodImpl::Il && !self.rt.ts.is_framework(md.asm)).then_some(target)
    }

    /// `IEquatable<t>.Equals` of `t`, when it implements it.
    fn equatable_target(&mut self, t: TypeId) -> Result<Option<MethodId>, String> {
        self.rt.ts.ensure_dispatch(t)?;
        for (i, _) in self.rt.ts.ty(t).interface_map.clone() {
            if !self.rt.ts.ty(i).name.starts_with("System.IEquatable`1") { continue; }
            let Some(decl) = self.rt.ts.method_named(i, "Equals", 1) else { continue };
            if let Some(m) = self.compiled_target(t, decl) { return Ok(Some(m)); }
        }
        Ok(None)
    }

    /// Gives a class that overrides `GetHashCode` the `Hash` and `KeyEq` roles, so the library hashes and compares
    /// its instances as keys by what the program wrote.
    pub(super) fn register_keys(&mut self, t: TypeId) -> Result<(), String> {
        if self.rt.ts.ty(t).kind == TypeKind::Interface { return Ok(()); }
        let obj = self.rt.ts.known_type("System.Object")?;
        let (Some(hash_decl), Some(equals_decl)) = (self.rt.ts.method_named(obj, "GetHashCode", 0), self.rt.ts.method_named(obj, "Equals", 1)) else { return Ok(()) };
        let Some(hash) = self.compiled_target(t, hash_decl) else { return Ok(()) };
        let equals = match self.equatable_target(t)? {
            Some(m) => Some(m),
            None => self.compiled_target(t, equals_decl),
        };
        let hash_key = self.want(hash)?;
        self.methods.entry(t).or_default().push((KEY_HASH_HOOK.to_string(), hash_key));
        if let Some(e) = equals {
            let key = self.want(e)?;
            self.methods.entry(t).or_default().push((KEY_EQ_HOOK.to_string(), key));
        }
        self.keyed = true;
        Ok(())
    }

    /// The functions `(comparer, a)` and `(comparer, a, b)` that hash and compare through an `IEqualityComparer<t>`.
    fn comparer_callables(&mut self, t: TypeId) -> Result<(FuncId, FuncId), String> {
        let iface = self.rt.ts.known_type("System.Collections.Generic.IEqualityComparer`1")?;
        let inst = self.rt.ts.instantiate_type(iface, &[t])?;
        let hash_decl = self.rt.ts.method_named(inst, "GetHashCode", 1).ok_or("IEqualityComparer<T>.GetHashCode is missing")?;
        let equals_decl = self.rt.ts.method_named(inst, "Equals", 2).ok_or("IEqualityComparer<T>.Equals is missing")?;
        self.decls.insert(hash_decl);
        self.decls.insert(equals_decl);
        let (hash_slot, equals_slot) = (self.slot(hash_decl), self.slot(equals_decl));
        let hash = self.synth(&format!("$comparer.hash.{hash_slot}"), 2, |tx| {
            let w = tx.tmp(3);
            tx.emit(Op::Method { dst: w, on: 0, name: Const::text(&hash_slot) });
            tx.copy(w + 2, 1);
            tx.emit(Op::Call { callee: w, receiver: None, args: Args::run(w + 1, 2), results: Results::one(w) });
            tx.give(w);
            Ok(())
        })?;
        let equals = self.synth(&format!("$comparer.equals.{equals_slot}"), 3, |tx| {
            let w = tx.tmp(4);
            tx.emit(Op::Method { dst: w, on: 0, name: Const::text(&equals_slot) });
            tx.copy(w + 2, 1);
            tx.copy(w + 3, 2);
            tx.emit(Op::Call { callee: w, receiver: None, args: Args::run(w + 1, 3), results: Results::one(w) });
            tx.give(w);
            Ok(())
        })?;
        Ok((hash, equals))
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    /// `R(dst)` = the `[hash, equal]` callables of the `IEqualityComparer<t>` in `R(comparer)`, or NIL for the default rules.
    pub(super) fn comparer_keying(&mut self, dst: usize, comparer: usize, t: TypeId) -> Result<(), String> {
        let (hash, equals) = self.g.comparer_callables(t)?;
        self.g.keyed = true;
        let (end, p, q, h, e) = (self.label(), self.tmp(2), self.tmp(2), self.tmp(1), self.tmp(1));
        self.constant(dst, Const::Nil);
        self.branch_nil(comparer, true, end);
        self.string_comparer_keying(dst, comparer, end)?;
        self.closure(p, hash);
        self.copy(p + 1, comparer);
        self.library(h, I::Bind, [p, p + 1]);
        self.closure(q, equals);
        self.copy(q + 1, comparer);
        self.library(e, I::Bind, [q, q + 1]);
        self.list_of(dst, &[h, e]);
        self.bind(end);
        Ok(())
    }

    /// Gives the keys of the table in `R(table)` the callables of `R(keying)`; NIL keeps the default rules.
    pub(super) fn apply_keying(&mut self, table: usize, keying: usize) {
        let (skip, args, r) = (self.label(), self.tmp(3), self.tmp(1));
        self.branch_nil(keying, true, skip);
        self.copy(args, table);
        self.element(args + 1, keying, 0);
        self.element(args + 2, keying, 1);
        self.library(r, I::TableKeying, [args, args + 1, args + 2]);
        self.bind(skip);
    }

    /// Gives the keys of the map or set in `R(table)` the equality of the `IEqualityComparer<t>` in `R(comparer)`.
    pub(super) fn keyed_by(&mut self, table: usize, comparer: usize, t: TypeId) -> Result<(), String> {
        let keying = self.tmp(1);
        self.comparer_keying(keying, comparer, t)?;
        self.apply_keying(table, keying);
        Ok(())
    }
}
