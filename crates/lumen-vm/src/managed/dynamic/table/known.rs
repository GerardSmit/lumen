//! What a read of a field found, kept for the place in the program that reads it: a field that an object lacks,
//! what its prototypes hold, and the fields of tables without a shape. Compiled code finds the own fields of
//! the few shapes a place met last itself and asks for all others.
//!
//! What holds for all tables of a shape is kept once for the program, by shape and name (see [`abi::Lookup`]),
//! so a place may meet any number of shapes. The rest is kept by place.
use super::access::{watch_table, Want};
use super::*;

/// How many kinds of receivers a place keeps an answer for.
const WAYS: usize = 4;
/// A place that asked to keep this many answers keeps few of the ones that follow: it meets too many kinds
/// of receivers, or what it reads changes too often.
const MOST: u32 = 64;
/// How many answers are kept by shape and name, a power of two.
const LOOKUPS: usize = match crate::heap::PROFILE {
    crate::heap::Profile::Standard => 1024,
    crate::heap::Profile::Embedded => 128,
    crate::heap::Profile::Minimal => 16,
};
const _: () = assert!(LOOKUPS.is_power_of_two());

/// Which receivers an answer is for.
enum For {
    /// All tables of the shape with the prototype, while no watched table changed since the count was this.
    Shape { shape: Rc<Shape>, proto: Value, changes: u32 },
    /// The table with this version.
    Version(u32),
}

#[derive(Clone)]
pub(super) enum Found { Nothing, Plain(Value), Getter(Value) }

#[derive(Default)]
pub(in crate::managed::dynamic) struct Known { ways: Vec<(For, Found)>, asked: u32 }

impl Context {
    fn t_lookup_key(&self, name: u32) -> u64 { abi::Lookup::key(name, self.state().activations.rule_set()) }

    /// What reading the field named by the constant `name` of a table like `on` gave before, while that holds.
    pub(super) fn t_looked_up(&self, on: &Value, name: u32) -> Option<Found> {
        let kept = self.state().lookups.borrow();
        let mask = kept.len().checked_sub(1)?;
        on.read_table(|t| {
            let shape = t.direct.shape;
            if shape == 0 { return None; }
            let key = self.t_lookup_key(name);
            let entry = &kept[abi::Lookup::index(shape, key, mask as u64) as usize];
            if entry.shape != shape || entry.key != key { return None; }
            if entry.kind == abi::LOOKUP_SLOT {
                let slot = t.fixed.as_ref()?.slots.get(entry.value.word().bits as usize)?;
                return (slot.tag() != abi::HOLE).then(|| Found::Plain(slot.clone()));
            }
            if entry.proto != t.direct.proto || entry.changes != table::changes() { return None; }
            Some(match entry.kind {
                abi::LOOKUP_GETTER => Found::Getter(entry.value.clone()),
                _ => Found::Plain(entry.value.clone()),
            })
        })?
    }

    /// The setter that a store in the field named by the constant `name` of a table like `on` called before, while
    /// that holds.
    pub(super) fn t_known_setter(&self, on: &Value, name: u32) -> Option<Value> {
        let kept = self.state().lookups.borrow();
        let mask = kept.len().checked_sub(1)?;
        on.read_table(|t| {
            let shape = t.direct.shape;
            if shape == 0 || t.flags != 0 { return None; }
            let key = self.t_lookup_key(name) | abi::Lookup::STORES;
            let entry = &kept[abi::Lookup::index(shape, key, mask as u64) as usize];
            let same = entry.shape == shape && entry.key == key && entry.proto == t.direct.proto && entry.changes == table::changes();
            same.then(|| entry.value.clone())
        })?
    }

    /// Keep the setter that a prototype has for the field `name`, a constant, of `on`.
    pub(super) fn t_keep_setter(&self, site: usize, on: &Value, name: u32) {
        if !self.t_plain_reads() || !self.t_asks(site) { return; }
        let field = self.constant(name);
        let Some((_, hint)) = self.name_hint(field) else { return };
        if on.table_kind() != Some(abi::OBJECT) || self.t_own_prop(on, field, hint.hash).is_some() || self.unboxed(on).is_some() { return; }
        let Some((shape, proto)) = on.read_table(|t| {
            let plain = t.flags == 0 && t.shaped_alone() && t.linear.is_empty() && t.keys.is_nil();
            plain.then(|| Some((t.fixed.as_ref()?.shape.share(), t.proto.clone()))).flatten()
        }).flatten() else { return };
        if !shape.grows() || proto.tag() == abi::NULL { return; }
        let Ok(Some(Prop::Getset(g))) = self.t_walk_from(on, |c| Ok(self.t_own_prop(c, field, hint.hash))) else { return };
        if g.set.is_nil() || !self.t_watch_classes(on) { return; }
        let changes = table::changes();
        if changes == u32::MAX { return; }
        self.t_keep_lookup(LookupSite {
            shape: Rc::as_ptr(&shape) as usize as u64, key: self.t_lookup_key(name) | abi::Lookup::STORES, proto: table::proto_key(&proto),
            changes, kind: abi::LOOKUP_SETTER, value: g.set, owner: proto,
        });
    }

    /// Keep that `class` itself has the initializer `init`, which `plan` enters, under the constant `name`.
    pub(in crate::managed::dynamic) fn t_keep_own(&self, class: &Value, name: u32, init: &Value, plan: &Plan) {
        let Some(at) = class.handle() else { return };
        if !self.t_watch_call(class) { return; }
        let changes = table::changes();
        if changes == u32::MAX { return; }
        self.t_keep_lookup(LookupSite {
            shape: at as usize as u64, key: self.t_lookup_key(name) | abi::Lookup::OWN,
            proto: u64::from(plan.index) | if plan.reads_target { abi::Lookup::ASKS } else { 0 },
            changes, kind: abi::LOOKUP_OWN, value: init.clone(), owner: class.clone(),
        });
    }

    fn t_keep_lookup(&self, entry: LookupSite) {
        let mut kept = self.state().lookups.borrow_mut();
        if kept.is_empty() {
            if kept.try_reserve_exact(LOOKUPS).is_err() { return; }
            kept.resize_with(LOOKUPS, LookupSite::default);
            self.state().activations.set_lookups(&kept);
        }
        let at = abi::Lookup::index(entry.shape, entry.key, kept.len() as u64 - 1) as usize;
        let old = core::mem::replace(&mut kept[at], entry);
        // What goes can be the last to hold a value, whose release runs code.
        drop(kept);
        drop(old);
    }

    /// Keep that every table of `shape` has the field `name`, a constant, in `slot`, where the place `site`
    /// already knows the slot for another shape.
    pub(super) fn t_keep_slot(&self, site: usize, name: u32, (shape, slot): (u64, u32)) {
        if shape == 0 || shape & 1 != 0 || slot >= abi::MAX_FIELDS as u32 { return; }
        if self.state().methods.borrow().get(site).is_none_or(|s| s.slot == 0 || s.shape == shape) { return; }
        self.t_keep_lookup(LookupSite {
            shape, key: self.t_lookup_key(name), kind: abi::LOOKUP_SLOT,
            value: Value::plain(Word { tag: abi::NIL, aux: 0, bits: u64::from(slot) }), ..LookupSite::default()
        });
    }

    /// The getter that `on` itself has for the field `name`, where reading that field calls it.
    pub(super) fn t_own_getter(&self, on: &Value, name: &Value) -> Option<Value> {
        if !self.t_plain_reads() { return None; }
        let (_, hint) = self.name_hint(name)?;
        let me = on.handle()?;
        on.read_table(|t| {
            if t.kind != abi::OBJECT { return None; }
            let at = t.find(hint.hash, |k| self.t_same(me, k, name))?;
            match t.map.get(at.checked_sub(t.count())?).map(|e| &e.val) {
                Some(Prop::Getset(g)) if !g.get.is_nil() => Some(g.get.clone()),
                _ => None,
            }
        })?
    }

    /// Whether the fields of objects are their keys, with prototypes behind them, and nothing else has a say in
    /// what a read gives.
    fn t_plain_reads(&self) -> bool {
        let rules = self.rules();
        rules.has(Rules::PROTOTYPE_FIELD) && rules.has(Rules::FIELDS_ARE_KEYS) && !rules.has(Rules::FIELD_ROLES)
    }

    /// Whether to look for what `site` could keep: always at first, and later now and then.
    fn t_asks(&self, site: usize) -> bool {
        let mut sites = self.state().reads.borrow_mut();
        if sites.len() <= site {
            let more = site + 1 - sites.len();
            if sites.try_reserve(more).is_err() { return false; }
            sites.resize_with(site + 1, Known::default);
        }
        let asked = &mut sites[site].asked;
        *asked = asked.wrapping_add(1);
        *asked <= MOST || *asked % 16 == 0
    }

    /// What the place `site` keeps for `on`.
    pub(super) fn t_known(&self, site: usize, on: &Value) -> Option<Found> {
        let sites = self.state().reads.borrow();
        let known = sites.get(site).filter(|k| !k.ways.is_empty())?;
        on.read_table(|t| {
            let same = |to: &For| match to {
                For::Shape { shape, proto, changes } => t.shaped_alone() && t.kind == abi::OBJECT
                    && t.direct.shape == Rc::as_ptr(shape) as usize as u64 && t.proto.handle() == proto.handle()
                    && t.proto.tag() == proto.tag() && *changes == table::changes(),
                #[cfg(target_pointer_width = "64")]
                For::Version(version) => t.direct.own_native == *version,
                #[cfg(not(target_pointer_width = "64"))]
                For::Version(_) => false,
            };
            known.ways.iter().find(|(to, _)| same(to)).map(|(_, found)| found.clone())
        })?
    }

    /// The value of `on.name` where [`Context::t_known`] found it.
    pub(super) fn t_answer(&self, on: &Value, found: Found) -> Res<Value> {
        match found {
            Found::Nothing => Ok(Value::NIL),
            Found::Plain(v) => Ok(v),
            Found::Getter(get) => match self.direct_getter(&get, on) {
                Some(done) => done,
                None => self.t_call_getter(on, &get),
            },
        }
    }

    /// Keep what a read of `on.name` finds for the place `site`, unless that can change unseen.
    pub(super) fn t_keep_read(&self, site: usize, on: &Value, name: &Value) {
        if !self.t_plain_reads() || self.rules().has(Rules::MISSING_THROWS)
            || self.state().module.hooks[Hook::Absent as usize] != abi::NONE || !self.t_asks(site) { return; }
        let (Some((to, found)), Some((index, _))) = (self.t_lasting(on, name), self.name_hint(name)) else { return };
        match to {
            // Only tables of one kind have a shape that grows. A table without a prototype that must not
            // find what every object has looks like one that does.
            For::Shape { shape, proto, changes } if shape.grows() && proto.tag() != abi::NULL => {
                let (kind, value) = match found {
                    Found::Nothing => (abi::LOOKUP_VALUE, Value::NIL),
                    Found::Plain(v) => (abi::LOOKUP_VALUE, v),
                    Found::Getter(get) => (abi::LOOKUP_GETTER, get),
                };
                self.t_keep_lookup(LookupSite {
                    shape: Rc::as_ptr(&shape) as usize as u64, key: self.t_lookup_key(index), proto: table::proto_key(&proto),
                    changes, kind, value, owner: proto,
                });
            }
            to => self.t_keep(site, to, found),
        }
    }

    fn t_keep(&self, site: usize, to: For, found: Found) {
        let mut sites = self.state().reads.borrow_mut();
        if sites.len() <= site {
            let more = site + 1 - sites.len();
            if sites.try_reserve(more).is_err() { return; }
            sites.resize_with(site + 1, Known::default);
        }
        let known = &mut sites[site];
        let old = if known.ways.len() < WAYS {
            if known.ways.try_reserve(1).is_err() { return; }
            known.ways.push((to, found));
            None
        } else {
            let at = known.asked as usize % WAYS;
            Some(core::mem::replace(&mut known.ways[at], (to, found)))
        };
        // What goes can be the last to hold a value, whose release runs code.
        drop(sites);
        drop(old);
    }

    /// What tells the tables like `on` for [`Context::t_lacks`].
    pub(in crate::managed::dynamic) fn t_likeness(&self, on: &Value) -> Option<(u64, u64, u32)> {
        on.read_table(|t| (t.direct.shape != 0).then(|| (t.direct.shape, t.direct.proto, table::changes())))?
    }

    /// The likeness of `on`, and its prototype, which has to stay alive with it, when reading the constant
    /// `name` of any table with that finds nothing and runs nothing.
    pub(in crate::managed::dynamic) fn t_lacks(&self, on: &Value, name: &Value) -> Option<((u64, u64, u32), Value)> {
        if !self.t_plain_reads() || self.rules().has(Rules::MISSING_THROWS)
            || self.state().module.hooks[Hook::Absent as usize] != abi::NONE { return None; }
        match self.t_lasting(on, name)? {
            (For::Shape { shape, proto, changes }, Found::Nothing) if shape.grows() && proto.tag() != abi::NULL =>
                Some(((Rc::as_ptr(&shape) as usize as u64, table::proto_key(&proto), changes), proto)),
            _ => None,
        }
    }

    fn t_lasting(&self, on: &Value, name: &Value) -> Option<(For, Found)> {
        let hash = self.name_hint(name)?.1.hash;
        let own = self.t_own_prop(on, name, hash);
        let kind = on.table_kind()?;
        if kind != abi::OBJECT {
            #[cfg(target_pointer_width = "64")]
            if let (abi::MAP, Some(Prop::Plain(v))) = (kind, own) {
                if v.tag() == abi::HOLE { return None; }
                return Some((For::Version(self.native_version(on, false)?), Found::Plain(v)));
            }
            return None;
        }
        if own.is_some() || self.unboxed(on).is_some() || self.hook(on, Hook::GetMissing).is_some() { return None; }
        let (shape, proto) = on.read_table(|t| {
            let plain = t.shaped_alone() && t.linear.is_empty() && t.keys.is_nil();
            plain.then(|| Some((t.fixed.as_ref()?.shape.share(), t.proto.clone()))).flatten()
        }).flatten()?;
        let found = match self.t_walk_from(on, |c| Ok(self.t_own_prop(c, name, hash))).ok()? {
            Some(Prop::Getset(g)) if g.get.is_nil() => Found::Nothing,
            Some(Prop::Getset(g)) => Found::Getter(g.get),
            Some(Prop::Plain(v)) if v.tag() != abi::HOLE => Found::Plain(v),
            Some(Prop::Plain(_)) => return None,
            // What every object has answers last.
            None if proto.tag() == abi::NULL => Found::Nothing,
            None => {
                if self.t_builtin(on, name, Want { presence: true, ..Want::FIELD }).ok()?.is_some() { return None; }
                watch_table(&self.t_extension_table(&self.state().globals, abi::ON_OBJECT).ok()??);
                Found::Nothing
            }
        };
        if !self.t_watch_classes(on) { return None; }
        let changes = table::changes();
        (changes != u32::MAX).then_some((For::Shape { shape, proto, changes }, found))
    }
}
