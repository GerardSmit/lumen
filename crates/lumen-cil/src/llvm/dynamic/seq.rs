//! Enumeration: enumerators over library collections, key-value pairs and the
//! iteration hooks that let the library iterate user types.
use super::calls::Fw;
use super::tx::{text, Tx};
use super::Gen;
use crate::types::{MethodId, MethodImpl, TypeId, TypeKind};
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::{Intrinsic as I, Service};
use lumen_vm::bytecode::jit::llvm::dynamic::{Const, Imm, Step};

const EQ: u32 = 0;
const STACK_NAME: &str = "System.Collections.Generic.Stack`1";
const GT: u32 = 4;
const ITERATOR_KEY: &str = "i";
const SOURCE_KEY: &str = "s";
const LENGTH_KEY: &str = "n";
const GROWTH_KEY: &str = "g";
const MODIFIED: &str = "Collection was modified; enumeration operation may not execute.";
const CURRENT_KEY: &str = "c";

pub(super) const ITERATE_HOOK: &str = "$iterate";
pub(super) const NEXT_HOOK: &str = "$next";
pub(super) const CLOSE_HOOK: &str = "$close";

/// The tag `TagOf` gives a table of the user's classes and structs.
const USER_TAG: i32 = (abi::REF + 1 + abi::ON_OBJECT as u32) as i32;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Seq {
    GetEnumerator,
    MoveNext,
    Current,
    Dispose,
}

pub(super) fn seq_kind(fw: &Fw) -> Option<Seq> {
    Some(match (fw.owner.as_str(), fw.name.as_str()) {
        ("System.Collections.Generic.IEnumerable`1" | "System.Collections.IEnumerable", "GetEnumerator") => Seq::GetEnumerator,
        ("System.Collections.IEnumerator", "MoveNext") => Seq::MoveNext,
        ("System.Collections.Generic.IEnumerator`1" | "System.Collections.IEnumerator", "get_Current") => Seq::Current,
        ("System.IDisposable", "Dispose") => Seq::Dispose,
        _ => return None,
    })
}

impl<'g, 'r> Tx<'g, 'r> {
    /// `R(dst)` = an enumerator over the iterable in `R(src)`. Dictionaries enumerate their entries.
    pub fn enum_new(&mut self, dst: usize, src: usize) {
        let (p, it, e, tg, k, f, not_map) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label());
        self.copy(p, src);
        self.intr(tg, I::TagOf, src, 1);
        self.int32(k, (abi::REF + 1 + u32::from(abi::ON_MAP)) as i32);
        self.compare(f, tg, k, EQ);
        self.branch(f, false, not_map);
        self.map_items(p, src);
        self.bind(not_map);
        self.intr(it, I::Iterator, p, 1);
        self.svc(Service::New, e, e, 0, abi::MAP);
        let key = self.tmp(1);
        self.load(key, text(ITERATOR_KEY));
        self.svc(Service::SetIndex, it, e, key, 0);
        let (track, skip, len) = (self.label(), self.label(), self.tmp(1));
        for on in [abi::ON_LIST, abi::ON_MAP, abi::ON_SET] {
            self.int32(k, (abi::REF + 1 + u32::from(on)) as i32);
            self.compare(f, tg, k, EQ);
            self.branch(f, true, track);
        }
        self.jump(skip);
        self.bind(track);
        self.intr(len, I::Length, src, 1);
        self.load(key, text(LENGTH_KEY));
        self.svc(Service::SetIndex, len, e, key, 0);
        self.load(key, text(SOURCE_KEY));
        self.svc(Service::SetIndex, src, e, key, 0);
        self.int32(k, (abi::REF + 1 + u32::from(abi::ON_LIST)) as i32);
        self.compare(f, tg, k, EQ);
        self.branch(f, true, skip);
        self.load(key, text(GROWTH_KEY));
        self.int32(len, 1);
        self.svc(Service::SetIndex, len, e, key, 0);
        self.bind(skip);
        self.copy(dst, e);
    }

    /// `R(reg)` = the elements of the list in `R(reg)` in the order enumeration shows them: a stack yields its top first.
    pub fn enumeration_order(&mut self, reg: usize) {
        let (tg, k, f, name, want, done) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label());
        self.intr(tg, I::TagOf, reg, 1);
        self.int32(k, (abi::REF + 1 + u32::from(abi::ON_LIST)) as i32);
        self.compare(f, tg, k, EQ);
        self.branch(f, false, done);
        self.intr(name, I::ClassName, reg, 1);
        self.load(want, text(STACK_NAME));
        self.compare(f, name, want, EQ);
        self.branch(f, false, done);
        self.intr(reg, I::ListReversed, reg, 1);
        self.bind(done);
    }

    /// An enumerator over the elements of `R(src)` in last-in-first-out order.
    pub fn enum_new_reversed(&mut self, dst: usize, src: usize) {
        let r = self.tmp(1);
        self.intr(r, I::ListReversed, src, 1);
        self.enum_new(dst, r);
    }

    /// Throws when the collection an enumerator walks changed its size since the enumerator was made.
    fn check_unchanged(&mut self, e: usize) {
        let (p, src, before, now, c, ok) = (self.tmp(3), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label());
        self.copy(p, e);
        self.load(p + 1, text(SOURCE_KEY));
        self.load(p + 2, Const::Nil);
        self.intr(src, I::MapGet, p, 3);
        self.branch_nil(src, true, ok);
        self.load(p + 1, text(LENGTH_KEY));
        self.intr(before, I::MapGet, p, 3);
        self.intr(now, I::Length, src, 1);
        let (strict, bad) = (self.label(), self.label());
        self.load(p + 1, text(GROWTH_KEY));
        let growth = self.tmp(1);
        self.intr(growth, I::MapGet, p, 3);
        self.branch_nil(growth, true, strict);
        self.compare(c, now, before, GT);
        self.branch(c, true, bad);
        self.jump(ok);
        self.bind(strict);
        self.compare(c, now, before, EQ);
        self.branch(c, true, ok);
        self.bind(bad);
        self.throw_new("System.InvalidOperationException", MODIFIED);
        self.bind(ok);
    }

    /// `MoveNext`, `Current` or `Dispose` of an enumerator made by [`Self::enum_new`], in `R(a0)`.
    pub fn enum_member(&mut self, what: Seq, a0: usize) {
        match what {
            Seq::GetEnumerator => {
                self.enumeration_order(a0);
                self.enum_new(a0, a0);
            }
            Seq::Dispose => {
                let (p, it) = (self.tmp(2), self.tmp(1));
                self.copy(p, a0);
                self.load(p + 1, text(ITERATOR_KEY));
                self.intr(it, I::RawGet, p, 2);
                self.close_iter(it);
            }
            Seq::Current => {
                let k = self.tmp(1);
                self.load(k, text(CURRENT_KEY));
                self.svc(Service::GetIndex, a0, a0, k, 0);
            }
            Seq::MoveNext => {
                let (key, it, p, v, tg, hole, c) = (self.tmp(1), self.tmp(1), self.tmp(2), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                let (done, end) = (self.label(), self.label());
                self.check_unchanged(a0);
                self.load(key, text(ITERATOR_KEY));
                self.svc(Service::GetIndex, it, a0, key, 0);
                self.copy(p, it);
                self.load(p + 1, Const::Hole);
                self.intr(v, I::Next, p, 2);
                self.intr(tg, I::TagOf, v, 1);
                self.int32(hole, abi::HOLE as i32);
                self.compare(c, tg, hole, EQ);
                self.branch(c, true, done);
                self.load(key, text(CURRENT_KEY));
                self.svc(Service::SetIndex, v, a0, key, 0);
                self.int32(a0, 1);
                self.jump(end);
                self.bind(done);
                self.int32(a0, 0);
                self.bind(end);
            }
        }
    }

    /// An interface member of enumeration that a library collection answers itself
    /// and a user type answers through its own method.
    pub fn dual_enumeration(
        &mut self, what: Seq, a0: usize, user: impl FnOnce(&mut Self) -> Result<(), String>,
    ) -> Result<(), String> {
        let (library, end, tg, k, f) = (self.label(), self.label(), self.tmp(1), self.tmp(1), self.tmp(1));
        self.intr(tg, I::TagOf, a0, 1);
        self.int32(k, USER_TAG);
        self.compare(f, tg, k, EQ);
        self.branch(f, false, library);
        let query = self.tmp(1);
        self.is_query(query, a0);
        self.branch_nil(query, false, library);
        user(self)?;
        self.jump(end);
        self.bind(library);
        self.enum_member(what, a0);
        self.bind(end);
        Ok(())
    }

    /// Members of collections that enumerate, and of the key-value pairs they enumerate.
    pub fn seq_framework(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let (owner, name) = (fw.owner.as_str(), fw.name.as_str());
        let generic = "System.Collections.Generic.";
        if let Some(rest) = owner.strip_prefix(generic) {
            if rest.contains("Enumerator") && !super::keys::from_il(owner) {
                let what = match name {
                    "MoveNext" => Seq::MoveNext,
                    "get_Current" => Seq::Current,
                    "Dispose" => Seq::Dispose,
                    _ => return Ok(false),
                };
                self.enum_member(what, a0);
                return Ok(true);
            }
            match (rest, name) {
                ("Stack`1", "GetEnumerator") => {
                    self.enum_new_reversed(a0, a0);
                    return Ok(true);
                }
                ("List`1" | "Queue`1" | "HashSet`1" | "Dictionary`2", "GetEnumerator") => {
                    self.enum_new(a0, a0);
                    return Ok(true);
                }
                (r, "GetEnumerator") if r.contains("Collection") && !super::keys::from_il(owner) => {
                    self.enum_new(a0, a0);
                    return Ok(true);
                }
                (r, "get_Count") if r.contains("Collection") && !super::keys::from_il(owner) => {
                    self.intr(a0, I::Length, a0, 1);
                    self.convert(a0, a0, abi::INT32, 0);
                    return Ok(true);
                }
                (r, "get_Key") if r.starts_with("KeyValuePair") => {
                    self.pair_item(a0, 0);
                    return Ok(true);
                }
                (r, "get_Value") if r.starts_with("KeyValuePair") => {
                    self.pair_item(a0, 1);
                    return Ok(true);
                }
                (r, ".ctor") if r.starts_with("KeyValuePair") && n == 3 => {
                    // R(a0) is the receiver slot of the constructor call; the pair is its value.
                    let p = self.tmp(2);
                    self.copy(p, a0 + 1);
                    self.copy(p + 1, a0 + 2);
                    let pair = self.tmp(1);
                    self.svc(Service::New, pair, p, 2, abi::LIST);
                    self.store_through(a0, pair);
                    return Ok(true);
                }
                (r, "Deconstruct") if r.starts_with("KeyValuePair") => {
                    let (k, v) = (self.tmp(1), self.tmp(1));
                    self.copy(k, a0);
                    self.pair_item(k, 0);
                    self.copy(v, a0);
                    self.pair_item(v, 1);
                    self.store_through(a0 + 1, k);
                    self.store_through(a0 + 2, v);
                    return Ok(true);
                }
                _ => {}
            }
        }
        if owner == "System.Environment" && name == "get_CurrentManagedThreadId" {
            self.int32(a0, 1);
            return Ok(true);
        }
        Ok(false)
    }

    fn pair_item(&mut self, a0: usize, at: i32) {
        let k = self.tmp(1);
        self.int32(k, at);
        self.svc(Service::GetIndex, a0, a0, k, 0);
    }
}

impl<'r> Gen<'r> {
    /// The implementation in `t` of the interface member, when `t` implements the interface.
    pub(super) fn interface_method(&mut self, t: TypeId, interface: &'static str, name: &str) -> Result<Option<MethodId>, String> {
        let Ok(iface) = self.rt.ts.known_type(interface) else { return Ok(None) };
        if !self.rt.ts.is_assignable(t, iface) { return Ok(None); }
        let Some(decl) = self.rt.ts.method_named(iface, name, 0) else { return Ok(None) };
        let (target, _) = self.rt.ts.resolve_virtual(t, decl)?;
        let md = self.rt.ts.method(target);
        if md.is_abstract() || (self.rt.ts.is_framework(md.asm) && (md.imp != MethodImpl::Il || !super::keys::from_il(&self.rt.ts.ty(md.owner).name))) { return Ok(None); }
        Ok(Some(target))
    }

    /// Registers `$iterate` and `$next` on user classes that implement the enumeration interfaces.
    pub(super) fn register_iteration(&mut self, t: TypeId) -> Result<(), String> {
        if self.rt.ts.ty(t).kind == TypeKind::Interface { return Ok(()); }
        if let Some(get) = self.interface_method(t, "System.Collections.IEnumerable", "GetEnumerator")? {
            let key = self.want(get)?;
            let wrapper = self.synth(&format!("$iterate#{}", get.0), 1, |tx| {
                let w = tx.tmp(2);
                tx.out.push(Step::Service { service: Service::Closure, a: w as u32, b: 0, c: 0, imm: Imm::Function(key) });
                tx.copy(w + 1, 0);
                tx.svc(Service::Call, w, 2, 2, 0);
                tx.out.push(Step::Return { src: Some(w) });
                Ok(())
            })?;
            self.methods.entry(t).or_default().push((ITERATE_HOOK.to_string(), wrapper));
        }
        if let Some(step) = self.interface_method(t, "System.Collections.IEnumerator", "MoveNext")? {
            let current = match self.rt.ts.known_type("System.Collections.IEnumerator") {
                Ok(i) => self.rt.ts.method_named(i, "get_Current", 0),
                Err(_) => None,
            };
            let Some(current) = current else { return Ok(()) };
            let (Ok((cur, _)), step_key) = (self.rt.ts.resolve_virtual(t, current), self.want(step)?) else { return Ok(()) };
            let cur_key = self.want(cur)?;
            let wrapper = self.synth(&format!("$next#{}", step.0), 1, |tx| {
                let (w, c, done) = (tx.tmp(2), tx.tmp(2), tx.label());
                tx.out.push(Step::Service { service: Service::Closure, a: w as u32, b: 0, c: 0, imm: Imm::Function(step_key) });
                tx.copy(w + 1, 0);
                tx.svc(Service::Call, w, 2, 2, 0);
                tx.branch(w, false, done);
                tx.out.push(Step::Service { service: Service::Closure, a: c as u32, b: 0, c: 0, imm: Imm::Function(cur_key) });
                tx.copy(c + 1, 0);
                tx.svc(Service::Call, c, 2, 2, 0);
                tx.out.push(Step::Return { src: Some(c) });
                tx.bind(done);
                tx.fail(abi::STOPPED);
                Ok(())
            })?;
            self.methods.entry(t).or_default().push((NEXT_HOOK.to_string(), wrapper));
            if let Some(dispose) = self.interface_method(t, "System.IDisposable", "Dispose")? {
                let key = self.want(dispose)?;
                self.methods.entry(t).or_default().push((CLOSE_HOOK.to_string(), key));
            }
        }
        Ok(())
    }
}
