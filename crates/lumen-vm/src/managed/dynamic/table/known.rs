//! What a read of a field found, kept for the place in the program that reads it: a field that an object lacks,
//! what its prototypes hold, and the fields of tables without a shape. Compiled code finds the own fields of
//! the few shapes a place met last itself and asks for all others.
//!
//! What holds for all tables of a shape is kept once for the program, by shape and name (see [`abi::Lookup`]),
//! so a place may meet any number of shapes. The rest is kept by place.
use super::access::Want;
use super::lookups::{identity, itself};
use super::*;

/// How many kinds of receivers a place keeps an answer for.
const WAYS: usize = 4;
/// A place that asked to keep this many answers keeps few of the ones that follow: it meets too many kinds
/// of receivers, or what it reads changes too often.
const MOST: u32 = 64;
/// Which receivers an answer is for.
enum For {
    /// All tables of the shape with the prototype, while no watched table changed since the count was this.
    Shape { shape: Rc<Shape>, proto: Value, changes: u32 },
    /// The table with this version.
    Version(u32),
    /// An object without a shape, by the token of its version.
    Token(u32),
    /// The object alone, while no watched table changed. It is one of them.
    Itself,
}

#[derive(Clone)]
pub(super) enum Found { Nothing, Plain(Value), Getter(Value) }

#[derive(Default)]
pub(in crate::managed::dynamic) struct Known { ways: Vec<(For, Found)>, asked: u32 }

/// What lies at the place that `entry` tells, which holds.
fn placed(entry: &LookupSite) -> Option<Found> {
    if entry.kind != abi::LOOKUP_PLACE { return None; }
    // SAFETY: a table counts a change when what it gave the address of is no longer there, and `owner` leads to it.
    Some(Found::Plain(unsafe { &*(entry.value.word().bits as usize as *const Value) }.clone()))
}

/// The shape, prototype and own slots that a compact receiver would
/// expose through a temporary table. A list has no named slots.
fn compact(payload: &Payload) -> Option<(u64, u64, &[Value])> {
    match &payload.kind {
        Kind::Dynamic(Object::Bare(b)) => Some((payload.shape, b.proto_key(), b.fields())),
        Kind::Dynamic(Object::List(_)) => Some((payload.shape & !abi::LIST_LENT, table::proto_key(&Value::NIL), &[])),
        _ => None,
    }
}

impl Context {
    pub(super) fn t_lookup_key(&self, name: u32) -> u64 { abi::Lookup::key(name, self.state().activations.rule_set()) }

    /// What reading the field named by the constant `name` of a table like `on` gave before, while that holds.
    pub(super) fn t_looked_up(&self, on: &Value, name: u32) -> Option<Found> {
        let kept = self.state().lookups.borrow();
        let payload = on.payload()?.borrow();
        let key = self.t_lookup_key(name);
        let (shape, proto, slots) = match &payload.kind {
            Kind::Dynamic(Object::Table(t)) => (identity(on, t), t.direct.proto, t.fixed.as_ref().map_or(&[][..], |f| &f.slots[..])),
            Kind::Dynamic(Object::Function(_)) => return kept.find(itself(on), key).filter(|e| e.changes == table::changes()).and_then(placed),
            _ => compact(&payload)?,
        };
        let entry = kept.find(shape, key)?;
        if entry.kind == abi::LOOKUP_SLOT {
            let slot = slots.get(entry.value.word().bits as usize)?;
            return (slot.tag() != abi::HOLE).then(|| Found::Plain(slot.clone()));
        }
        if entry.proto != proto || entry.changes != table::changes() { return None; }
        Some(match entry.kind {
            abi::LOOKUP_GETTER => Found::Getter(entry.value.clone()),
            abi::LOOKUP_PLACE => placed(entry)?,
            _ => Found::Plain(entry.value.clone()),
        })
    }

    /// The setter that a store in the field named by the constant `name` of a table like `on` called before, while
    /// that holds.
    pub(super) fn t_known_setter(&self, on: &Value, name: u32) -> Option<Value> {
        let kept = self.state().lookups.borrow();
        on.read_table(|t| {
            if t.direct.shape == 0 || t.flags != 0 { return None; }
            let entry = kept.find(t.direct.shape, self.t_lookup_key(name) | abi::Lookup::STORES)?;
            (entry.kind == abi::LOOKUP_SETTER && entry.proto == t.direct.proto && entry.changes == table::changes()).then(|| entry.value.clone())
        })?
    }

    /// Keep that a store of the field with the constant `name` leads tables of the shape `before` with the prototype
    /// `proto` to the shape `after`, while the count of changes is `changes`.
    pub(super) fn t_keep_step(&self, name: u32, before: u64, after: &Rc<Shape>, proto: &Value, changes: u32) {
        self.t_keep_lookup(LookupSite {
            shape: before, key: self.t_lookup_key(name) | abi::Lookup::STORES, proto: table::proto_key(proto), changes, kind: abi::LOOKUP_ADD,
            value: Value::plain(Word { tag: abi::NIL, aux: after.names.len() as u32, bits: Rc::as_ptr(after) as usize as u64 }), owner: proto.clone(),
        });
    }

    /// Keep what a store under the name `name`, a constant, did to an object that had the shape `before`: it replaced the
    /// field or added it.
    pub(super) fn t_keep_put(&self, on: &Value, name: &Value, before: u64) {
        if before == 0 || !self.t_plain_reads() || !keys::plain_name(name) || !self.t_name_asks(name) { return; }
        let Some((index, hint)) = self.name_hint(name) else { return };
        let Some((after, proto, slot)) = on.read_table(|t| {
            let f = t.fixed.as_ref().filter(|f| f.shape.grows() && t.flags == 0 && t.shaped_alone())?;
            Some((f.shape.share(), t.proto.clone(), f.shape.names.iter().position(|n| n.same(name))?))
        }).flatten() else { return };
        if Rc::as_ptr(&after) as usize as u64 == before { return self.t_keep_own_slot(before, index, slot); }
        let changes = table::changes();
        let plain = hint.adds.borrow().iter().any(|(of, closed, at)| !closed && *at == changes && of.tag() == proto.tag() && of.handle() == proto.handle());
        if plain && slot + 1 == after.names.len() { self.t_keep_step(index, before, &after, &proto, changes); }
    }

    /// Keep that the objects of the shape with this address have the field with the constant index `name` in `slot`.
    fn t_keep_own_slot(&self, shape: u64, name: u32, slot: usize) {
        self.t_keep_lookup(LookupSite {
            shape, key: self.t_lookup_key(name), kind: abi::LOOKUP_SLOT,
            value: Value::plain(Word { tag: abi::NIL, aux: 0, bits: slot as u64 }), ..LookupSite::default()
        });
    }

    /// Keep what an object like `on` has or inherits under the text `key`, where that is a name of the program.
    pub(super) fn t_keep_indexed(&self, on: &Value, key: &Value) {
        if !self.t_plain_reads() || self.rules().has(Rules::BINDS_METHODS) || !keys::plain_name(key) { return; }
        let Some((index, _)) = self.name_hint(key) else { return };
        let own = on.read_properties(|t| {
            let shape = match t {
                Properties::Bare(b, shape) if b.proto_key() != 0 => shape,
                Properties::Table(t) => &t.fixed.as_ref().filter(|f| f.shape.grows() && t.shaped_alone())?.shape,
                _ => return None,
            };
            Some((shape.address(), shape.names.iter().position(|n| n.same(key))?))
        }).flatten();
        match own {
            Some((shape, slot)) => if self.t_name_asks(key) { self.t_keep_own_slot(shape, index, slot) },
            None => self.t_keep_read(None, on, key),
        }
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
        if !shape.grows() { return; }
        let Ok(Some(Prop::Getset(g))) = self.t_walk_from(on, |c| Ok(self.t_own_prop(c, field, hint.hash))) else { return };
        if g.set.is_nil() || !self.t_watch_classes(on, Some(&[hint.hash])) { return; }
        let changes = table::changes();
        if changes == u32::MAX { return; }
        self.t_keep_lookup(LookupSite {
            shape: Rc::as_ptr(&shape) as usize as u64, key: self.t_lookup_key(name) | abi::Lookup::STORES, proto: table::proto_key(&proto),
            changes, kind: abi::LOOKUP_SETTER, value: g.set, owner: proto,
        });
    }

    /// Keep that a copy of a table of `shape` gets its `count` fields as they are, and that `root` is the shape of new
    /// records.
    pub(super) fn t_keep_copies(&self, shape: u64, count: usize, root: &Rc<Shape>) {
        self.t_keep_lookup(LookupSite {
            shape, key: self.t_lookup_key(0) | abi::Lookup::COPIES, proto: Rc::as_ptr(root) as usize as u64, changes: table::changes(),
            kind: abi::LOOKUP_COPY, value: Value::plain(Word { tag: abi::NIL, aux: count as u32, bits: 0 }), ..LookupSite::default()
        });
    }

    /// Keep whether objects like `on` have or inherit the field `name`, a constant, as `on` does when `found`.
    pub(super) fn t_keep_presence(&self, on: &Value, name: &Value, found: bool) {
        if !self.t_plain_reads() || on.table_kind() != Some(abi::OBJECT) || !self.t_name_asks(name) { return; }
        let Some((index, hint)) = self.name_hint(name) else { return };
        let key = self.t_lookup_key(index) | abi::Lookup::HAS;
        let Some((shape, proto, slot)) = on.read_table(|t| {
            let kept = self.state().lookups.borrow().find(t.direct.shape, key).is_some_and(|e| (e.proto, e.changes) == (t.direct.proto, table::changes()));
            if kept { return None; }
            let f = t.fixed.as_ref().filter(|f| f.shape.grows() && t.shaped_alone() && t.linear.is_empty() && t.keys.is_nil() && t.flags & BOXED == 0)?;
            Some((f.shape.address(), t.proto.clone(), f.shape.names.iter().position(|n| n.same(name))))
        }).flatten() else { return };
        let names = Some(&[hint.hash, self.hook_name(Hook::Contains)][..]);
        let bits = match slot {
            Some(slot) => slot as u64 + abi::Lookup::HAS_SLOTS,
            // The methods of the library change without a count.
            None if !matches!(self.t_method_word(on, name), Ok(None)) => return,
            None => u64::from(found),
        };
        if self.hook(on, Hook::Contains).is_some() || !self.t_watch_added(abi::ON_OBJECT, names) || !self.t_watch_classes(on, names) { return; }
        let changes = table::changes();
        if changes == u32::MAX { return; }
        self.t_keep_lookup(LookupSite {
            shape, key, proto: table::proto_key(&proto), changes,
            kind: abi::LOOKUP_HAS, value: Value::plain(Word { tag: abi::NIL, aux: 0, bits }), owner: proto,
        });
    }

    /// Keep whether the objects with the prototype and of the kind of `v`, or the values with its tag, are instances of
    /// `class`.
    pub(super) fn t_keep_instance(&self, v: &Value, class: &Value, yes: bool) {
        // What a class is an instance of depends on its own class, too.
        let told = if v.tag() != abi::REF { Some((abi::Lookup::PLAIN | v.tag(), Value::NIL)) } else {
            v.read_table(|t| (t.linear.is_empty() && t.kind != abi::CLASS).then(|| (t.kind, t.proto.clone()))).flatten()
        };
        let Some((kind, proto)) = told else { return };
        let Some(key) = class.handle().and_then(|at| abi::Lookup::instances(at as usize as u64, self.state().activations.rule_set())) else { return };
        if class.table_kind() == Some(abi::TUPLE) || !self.state().lookups.borrow_mut().asks() { return; }
        let mut names = [self.hook_name(Hook::HasInstance); 2];
        if self.rules().has(Rules::PROTOTYPE_FIELD) {
            let Some((name, hash)) = self.prototype_name().ok().and_then(|name| self.hash(&name).ok().map(|hash| (name, hash))) else { return };
            // A bound function stands for what it calls.
            let Some(fields) = class.with_function(|f| f.target.is_nil().then(|| f.fields.clone())).unwrap_or_else(|| Some(class.clone())) else { return };
            let Some(Prop::Plain(inherited) | Prop::Locked(_, inherited)) = self.t_own_prop(&fields, &name, hash) else { return };
            // Whether something is called is not told by its kind.
            if self.hook(class, Hook::GetMissing).is_some() || self.t_common(abi::ON_FUNCTION).is_some_and(|f| f.same(&inherited)) { return; }
            names[1] = hash;
            access::watch_table(&fields, Some(&names));
        }
        if !self.t_watch_call(class, Some(&names)) || !self.t_watch_classes(v, Some(&names)) { return; }
        let changes = table::changes();
        if changes == u32::MAX { return; }
        self.t_keep_lookup(LookupSite {
            shape: table::proto_key(&proto), key, proto: u64::from(kind), changes, owner: proto, value: class.clone(),
            kind: if yes { abi::LOOKUP_INSTANCE } else { abi::LOOKUP_NO_INSTANCE },
        });
    }

    /// Keep that `class` itself has the initializer `init`, which `plan` enters, under the constant `name`.
    pub(in crate::managed::dynamic) fn t_keep_own(&self, class: &Value, name: u32, init: &Value, plan: &Plan) {
        let Some(at) = class.handle() else { return };
        let Ok(hash) = self.hash(self.constant(name)) else { return };
        if !self.t_watch_call(class, Some(&[hash])) { return; }
        let changes = table::changes();
        if changes == u32::MAX { return; }
        self.t_keep_lookup(LookupSite {
            shape: at as usize as u64, key: self.t_lookup_key(name) | abi::Lookup::OWN,
            proto: u64::from(plan.index) | if plan.reads_target { abi::Lookup::ASKS } else { 0 },
            changes, kind: abi::LOOKUP_OWN, value: init.clone(), owner: class.clone(),
        });
    }

    #[cfg(test)]
    pub(in crate::managed::dynamic) fn t_keeps_own(&self, class: &Value, name: u32) -> bool {
        let Some(at) = class.handle() else { return false };
        self.state().lookups.borrow().find(at as usize as u64, self.t_lookup_key(name) | abi::Lookup::OWN).is_some()
    }

    /// Teach the shape once, across all sites. A site with another shape also publishes
    /// this slot in the shared lookup table, even when the shape index has a collision.
    pub(super) fn t_keep_slot(&self, on: &Value, site: usize, name: u32, (shape, slot): (u64, u32)) {
        if shape == 0 || shape & 1 != 0 || slot >= abi::MAX_FIELDS as u32 { return; }
        let mut collision = false;
        if let Some((at, key)) = abi::ShapeSlots::key(name, self.state().activations.rule_set()).filter(|_| slot <= abi::ShapeSlots::SLOT) {
            on.read_properties(|t| {
                let layout = match t {
                    Properties::Bare(_, layout) => layout,
                    Properties::Table(t) => match &t.fixed { Some(f) => &f.shape, None => return },
                };
                if layout.address() != shape { return; }
                let entry = &layout.slots.0[at];
                let kept = entry.get();
                collision = kept != 0 && kept & !abi::ShapeSlots::SLOT != key;
                // A shared lookup can satisfy a miss without teaching the
                // local site. Let the latest proved slot warm the shape
                // index too. Readers always match the entire key.
                entry.set(key | slot);
            });
        }
        // If another field displaces this one, a shared lookup can
        // still answer without waiting for a second layout.
        if collision || self.state().methods.borrow().get(site).is_some_and(|s| s.slot != 0 && s.shape != shape) {
            self.t_keep_own_slot(shape, name, slot as usize);
        }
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

    /// [`Context::t_asks`] for a place that keeps nothing itself: all of them that read the name ask together.
    fn t_name_asks(&self, name: &Value) -> bool {
        let Some((_, hint)) = self.name_hint(name) else { return false };
        let asked = hint.asked.get().wrapping_add(1);
        hint.asked.set(asked);
        asked <= MOST || asked % 16 == 0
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
                For::Token(_) | For::Itself => false,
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

    /// Keep what a read of `on.name` finds for the place `site`, or for all when there is none, unless that can change
    /// unseen.
    pub(super) fn t_keep_read(&self, site: Option<usize>, on: &Value, name: &Value) {
        if !self.t_plain_reads() || self.rules().has(Rules::MISSING_THROWS)
            || self.state().module.hooks[Hook::Absent as usize] != abi::NONE
            || self.t_keep_place(on, name, false) || !site.map_or_else(|| self.t_name_asks(name), |site| self.t_asks(site)) { return; }
        let (Some((to, found)), Some((index, _))) = (self.t_lasting(on, name), self.name_hint(name)) else { return };
        match to {
            // Only tables of one kind have a shape that grows.
            For::Shape { shape, proto, changes } if shape.grows() =>
                self.t_keep_found((Rc::as_ptr(&shape) as usize as u64, table::proto_key(&proto), proto), index, changes, found),
            For::Token(token) => {
                let Some((key, proto)) = on.read_table(|t| (t.direct.proto, t.proto.clone())) else { return };
                self.t_keep_found((abi::Lookup::TOKEN | u64::from(token), key, proto), index, table::changes(), found);
            }
            For::Itself => {
                let Some(key) = on.read_table(|t| t.direct.proto) else { return };
                self.t_keep_found((itself(on), key, on.clone()), index, table::changes(), found);
            }
            to => if let Some(site) = site { self.t_keep(site, to, found) },
        }
    }

    /// Keep where the value lies that a read of `on.name` gives, for a constant name and an object that is known by its
    /// address. `stores` is for stores that replace it. Answers whether that is kept.
    pub(super) fn t_keep_place(&self, on: &Value, name: &Value, stores: bool) -> bool {
        if cfg!(not(target_pointer_width = "64")) || !self.t_plain_reads() { return false; }
        let Some((index, hint)) = self.name_hint(name) else { return false };
        let (start, proto) = match on.with_function(|f| (f.target.is_nil() && !f.fields.is_nil()).then(|| f.fields.clone())) {
            Some(fields) => (fields, 0),
            None => {
                let proto = on.read_table(|t| (t.kind == abi::CLASS && t.direct.shape == 0).then_some(t.direct.proto)).flatten();
                (proto.is_some().then(|| on.clone()), proto.unwrap_or(0))
            }
        };
        let Some(start) = start.filter(|_| self.t_name_asks(name)) else { return false };
        let names = [hint.hash, self.hook_name(Hook::GetMissing)];
        let holder = self.t_walk(&start, |c| {
            let Some(me) = c.handle() else { return Ok(None) };
            let at = c.read_table(|t| t.find(hint.hash, |k| self.t_same(me, k, name))).flatten();
            if at.is_none() {
                if stores || self.hook(c, Hook::GetMissing).is_some() { return Ok(Some(None)); }
                access::watch_table(c, Some(&names));
            }
            Ok(at.map(|at| Some((c.clone(), at))))
        });
        let Ok(Some(Some((holder, at)))) = holder else { return false };
        let Some((address, writes)) = holder.edit_table(|t| t.place(at, hint.hash)).flatten() else { return false };
        let changes = table::changes();
        if changes == u32::MAX || stores && !writes { return false; }
        self.t_keep_lookup(LookupSite {
            shape: itself(on), key: self.t_lookup_key(index) | if stores { abi::Lookup::STORES } else { 0 }, proto, changes,
            kind: abi::LOOKUP_PLACE, value: Value::plain(Word { tag: abi::NIL, aux: u32::from(writes && holder.same(&start)), bits: address }), owner: on.clone(),
        });
        true
    }

    /// Keep `found` for the field with the constant index `name` of what `shape` stands for, with the prototype
    /// that `proto` stands for.
    fn t_keep_found(&self, (shape, proto, owner): (u64, u64, Value), name: u32, changes: u32, found: Found) {
        if changes == u32::MAX { return; }
        let (kind, value) = match found {
            Found::Nothing => (abi::LOOKUP_VALUE, Value::NIL),
            Found::Plain(v) => (abi::LOOKUP_VALUE, v),
            Found::Getter(get) => (abi::LOOKUP_GETTER, get),
        };
        self.t_keep_lookup(LookupSite { shape, key: self.t_lookup_key(name), proto, changes, kind, value, owner });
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

    /// What tells the tables like `on`: their shape and prototype, and the count of changes.
    pub(in crate::managed::dynamic) fn t_likeness(&self, on: &Value) -> Option<(u64, u64, u32)> {
        let payload = on.payload()?.borrow();
        let (shape, proto) = match &payload.kind {
            Kind::Dynamic(Object::Table(t)) => (t.direct.shape, t.direct.proto),
            _ => {
                let (shape, proto, _) = compact(&payload)?;
                (shape, proto)
            }
        };
        (shape != 0).then(|| (shape, proto, table::changes()))
    }

    /// Whether `on` is a list that has no more than elements, so that a name only finds what all lists have.
    pub(in crate::managed::dynamic) fn t_only_elements(&self, on: &Value) -> bool {
        on.payload().map(|p| p.borrow()).is_some_and(|p| match &p.kind {
            Kind::Dynamic(Object::List(_)) => p.shape & !abi::LIST_LENT == PLAIN_LIST,
            Kind::Dynamic(Object::Table(t)) => t.direct.shape == PLAIN_LIST && t.direct.proto == table::proto_key(&Value::NIL),
            _ => false,
        })
    }

    /// Whether reading the constant `name` of any such list finds nothing and runs nothing, until the program runs
    /// again. This is only told after a lookup of that name.
    pub(in crate::managed::dynamic) fn t_lists_lack(&self, name: &Value) -> bool {
        let hooks = &self.state().module.hooks;
        if !self.t_plain_reads() || self.rules().has(Rules::MISSING_THROWS) || hooks[Hook::Absent as usize] != abi::NONE
            || !self.steps_as_declared() { return false; }
        let Some((_, hint)) = self.name_hint(name) else { return false };
        let lacks = |kind| {
            self.t_kind_lacks(kind, hint.hash, |me, k| self.t_same(me, k, name))
                && (hooks[Hook::GetMissing as usize] == abi::NONE || self.t_kind_lacks(kind, self.hook_name(Hook::GetMissing), |_, _| true))
        };
        self.t_method_slot(abi::ON_LIST, name).is_some_and(|(slot, key)| slot.get() == (key, abi::NONE))
            && lacks(abi::ON_LIST) && lacks(abi::ON_OBJECT)
    }

    /// Whether reading the constant `name` of an object with this likeness is known to find nothing and to run nothing.
    fn t_known_absent(&self, (shape, proto, changes): (u64, u64, u32), name: u32) -> bool {
        self.state().lookups.borrow().find(shape, self.t_lookup_key(name))
            .is_some_and(|e| e.kind == abi::LOOKUP_VALUE && e.value.is_nil() && e.proto == proto && e.changes == changes)
    }

    /// Whether objects with this likeness are known to be no functions by a hook and to have nothing under the
    /// constant `name`. That holds until the program runs again.
    pub(in crate::managed::dynamic) fn t_ordinary(&self, like: (u64, u64, u32), name: &Value) -> bool {
        let call = self.state().module.hooks[Hook::Call as usize];
        self.name_hint(name).is_some_and(|(name, _)| self.t_known_absent(like, name)) && (call == abi::NONE || self.t_known_absent(like, call))
    }

    /// Keep what [`Context::t_ordinary`] tells of the likes of `on`.
    pub(in crate::managed::dynamic) fn t_keep_ordinary(&self, on: &Value, name: &Value) {
        self.t_keep_read(None, on, name);
        let call = self.state().module.hooks[Hook::Call as usize];
        if call != abi::NONE { self.t_keep_read(None, on, self.constant(call)); }
    }

    fn t_lasting(&self, on: &Value, name: &Value) -> Option<(For, Found)> {
        let hash = self.name_hint(name)?.1.hash;
        let own = self.t_own_prop(on, name, hash);
        let kind = on.table_kind()?;
        if !matches!(kind, abi::OBJECT | abi::CLASS) {
            #[cfg(target_pointer_width = "64")]
            if let (abi::MAP, Some(Prop::Plain(v))) = (kind, own) {
                if v.tag() == abi::HOLE { return None; }
                return Some((For::Version(self.native_version(on, false)?), Found::Plain(v)));
            }
            return None;
        }
        // A value of the object itself can be replaced without a sign.
        let locked = matches!(own, Some(Prop::Locked(..)));
        if matches!(own, Some(Prop::Plain(_))) || self.unboxed(on).is_some() || self.hook(on, Hook::GetMissing).is_some() { return None; }
        let (shape, proto) = on.read_table(|t| {
            let plain = t.shaped_alone() && t.linear.is_empty() && t.keys.is_nil();
            (plain.then(|| Some(t.fixed.as_ref()?.shape.share())).flatten(), t.proto.clone())
        })?;
        #[cfg(target_pointer_width = "64")]
        let token = if shape.is_none() { self.native_version(on, true) } else { None };
        #[cfg(not(target_pointer_width = "64"))]
        let token: Option<u32> = None;
        // Few objects are watched, those that others inherit from among them, so an answer for each is worth it.
        let itself = cfg!(target_pointer_width = "64") && on.read_table(|t| {
            (t.flags & WATCHED != 0 || t.kind == abi::CLASS && t.direct.shape == 0) && t.weak == 0 && !t.scope && !t.separate && !t.opaque && t.properties.is_nil() && t.keys.is_nil() && t.linear.is_empty()
        }) == Some(true);
        if shape.is_none() && token.is_none() && !itself || locked && token.is_some() { return None; }
        let found = if let Some(own) = own { Some(own) } else { self.t_walk_from(on, |c| Ok(self.t_own_prop(c, name, hash))).ok()? };
        let found = match found {
            Some(Prop::Getset(g)) if g.get.is_nil() => Found::Nothing,
            Some(Prop::Getset(g)) => Found::Getter(g.get),
            Some(Prop::Plain(v)) if v.tag() != abi::HOLE => Found::Plain(v),
            Some(Prop::Locked(_, v)) if locked => Found::Plain(v),
            Some(Prop::Plain(_) | Prop::Locked(..)) => return None,
            // What every object has answers last.
            None if proto.tag() == abi::NULL => Found::Nothing,
            None => {
                if self.t_builtin(on, name, Want { presence: true, ..Want::FIELD }).ok()?.is_some() { return None; }
                let added = if on.table_kind() == Some(abi::CLASS) { abi::ON_FUNCTION } else { abi::ON_OBJECT };
                if !self.t_watch_added(added, Some(&[hash, self.hook_name(Hook::GetMissing)])) { return None; }
                Found::Nothing
            }
        };
        let names = [hash, self.hook_name(Hook::GetMissing)];
        if shape.is_none() && token.is_none() { access::watch_table(on, Some(&names)); }
        if !self.t_watch_classes(on, Some(&names)) { return None; }
        let changes = table::changes();
        if changes == u32::MAX { return None; }
        let to = match (shape, token) {
            (Some(shape), _) => For::Shape { shape, proto, changes },
            (None, Some(token)) => For::Token(token),
            (None, None) => itself.then_some(For::Itself)?,
        };
        Some((to, found))
    }
}
