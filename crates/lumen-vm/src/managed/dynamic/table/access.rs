//! Reading and writing keys and fields under the language rules.
use alloc::vec;
use super::proto::{GUARD_ERASE, GUARD_MEMBERS, GUARD_READ, GUARD_WRITE};
use super::*;

const MAX_HOPS: u32 = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Space {
    /// `on[key]`.
    Index,
    /// `on.name`.
    Field,
}

#[derive(Clone, Copy)]
pub(super) struct Want {
    pub space: Space,
    /// The result is called with the receiver in front. Built-in methods then
    /// need no bound function.
    pub call: bool,
    /// Only the default procedure: no override of the field roles and no missing-field hook.
    pub bare: bool,
}

pub(super) enum Raw {
    Absent,
    Hole,
    Plain(Value),
    Getset(Value, Value),
}

fn int_key(rules: Rules, key: &Value) -> Option<i64> {
    if key.tag() == abi::BOOL && rules.has(Rules::BOOL_IS_INT) {
        return key.as_bool().map(i64::from);
    }
    key.as_index().or_else(|| {
        if !rules.has(Rules::TRUNCATED_POSITIONS) { return None; }
        key.as_num().filter(|n| n.is_finite() && n.abs() < 9.0e15).map(|n| n as i64)
    })
}

fn item_at(lay: Layout, rules: Rules, t: &Table, index: i64) -> Option<usize> {
    match lay {
        Layout::Positional => at(rules.index(), index, t.items.len()),
        Layout::Array => array_slot(index, t.items.len()),
        Layout::Hashed => None,
    }
}

/// Whether the stored key `stored` is the number or text `key`: texts that are no symbols are equal
/// by their bytes.
fn same_key(stored: &Value, key: &Value) -> bool {
    if stored.same(key) { return true; }
    let (a, b) = (stored.word(), key.word());
    if a.tag != abi::TEXT || b.tag != abi::TEXT || (a.aux | b.aux) & abi::TEXT_SYMBOL != 0 { return false; }
    stored.with_text(|x| key.with_text(|y| x.bytes() == y.bytes())).flatten() == Some(true)
}

fn number_key(rules: Rules, key: &Value) -> Value {
    let Some(n) = key.as_num() else { return key.clone() };
    if rules.has(Rules::NUMERIC_KEYS_UNIFY) {
        if let Some(i) = Value::num(n).as_index() { return Value::int(i); }
    }
    if key.tag() != abi::NUM { return key.clone(); }
    if n.is_nan() { Value::num(f64::NAN) } else if n == 0.0 { Value::num(0.0) } else { key.clone() }
}

/// The value a field of a value type of `kind` holds after `value` is stored over `old`: under
/// [`Rules::FIELDS_KEEP_KIND`] a number keeps the kind, integer or double, the field had.
fn kept_kind(rules: Rules, kind: u32, old: &Value, value: Value) -> Value {
    if kind != abi::VALUE || !rules.has(Rules::FIELDS_KEEP_KIND) { return value; }
    match (old.tag(), value.tag(), value.as_num()) {
        (abi::NUM, abi::INT, Some(n)) => Value::num(n),
        (abi::INT, abi::NUM, Some(n)) => Value::int(n as i64),
        _ => value,
    }
}

impl Context {
    /// Kind of a table and whether it rejects writes.
    pub(super) fn t_shape(&self, on: &Value) -> Option<(u32, bool)> {
        on.read_table(|t| (t.kind, t.frozen() || t.kind == abi::TUPLE))
    }

    /// The key as the table stores it: text for object fields, unified numbers.
    pub(super) fn t_normal(&self, kind: u32, key: &Value) -> Res<Value> {
        let rules = self.rules();
        let as_text = rules.has(Rules::TEXT_KEYS) && fielded(kind);
        match key.tag() {
            abi::REF | abi::TEXT | abi::SHORT => if as_text && !key.is_text() { self.t_text_key(key) } else { Ok(key.clone()) },
            _ if as_text => self.t_text_key(key),
            abi::INT32 | abi::FLOAT32 | abi::NUM => Ok(number_key(rules, key)),
            abi::BOOL if rules.has(Rules::BOOL_IS_INT) && rules.has(Rules::NUMERIC_KEYS_UNIFY) => {
                Ok(Value::int(key.as_bool().map_or(0, i64::from)))
            }
            _ => Ok(key.clone()),
        }
    }

    fn t_text_key(&self, key: &Value) -> Res<Value> {
        let text = self.display(key, false)?;
        self.new_text(&text)
    }

    /// Key equality while the table `me` is borrowed.
    pub(super) fn t_same(&self, me: Handle, stored: &Value, probe: &Value) -> bool {
        if stored.same(probe) { return true; }
        if stored.tag() == abi::TEXT && probe.tag() == abi::TEXT { return self.identical(stored, probe); }
        let (Some(a), Some(b)) = (stored.handle(), probe.handle()) else { return false };
        if a == me || b == me { return false; }
        self.identical(stored, probe)
    }

    pub(super) fn t_raw(&self, on: &Value, kind: u32, key: &Value) -> Res<Raw> {
        self.t_raw_at(on, kind, key).map(|(raw, _)| raw)
    }

    /// [`Self::t_raw`], with the position of a property found by key.
    fn t_raw_at(&self, on: &Value, kind: u32, key: &Value) -> Res<(Raw, Option<usize>)> {
        let rules = self.rules();
        let lay = layout(kind, rules);
        if lay != Layout::Hashed {
            if let Some(i) = int_key(rules, key) {
                let found = on.read_table(|t| item_at(lay, rules, t, i).and_then(|p| t.items.get(p).cloned())).flatten();
                match found {
                    Some(v) if v.tag() == abi::HOLE => return Ok((Raw::Hole, None)),
                    Some(v) => return Ok((Raw::Plain(v), None)),
                    None if lay == Layout::Positional => return Ok((Raw::Absent, None)),
                    None => {}
                }
            }
        }
        let Some(me) = on.handle() else { return Ok((Raw::Absent, None)) };
        let hint = self.name_hint(key).map(|(_, hint)| &hint.field);
        match on.read_table(|t| match hint {
            _ if t.bare() => Some(None),
            Some(at) => t.plain_at(at.get() as usize, key).map(Some),
            None => None,
        }) {
            None | Some(Some(None)) => return Ok((Raw::Absent, None)),
            Some(Some(Some(v))) => return Ok((Raw::Plain(v), hint.map(|at| at.get() as usize))),
            Some(None) => {}
        }
        let (hash, stored) = self.t_hashing(on, key)?;
        let adopt = stored.is_none() && key.is_text();
        let key = stored.as_ref().unwrap_or(key);
        let found = on.read_table(|t| {
            let at = t.find(hash, |k| self.t_same(me, k, key))?;
            if let Some(hint) = hint { hint.set(at as u32); }
            Some((at, adopt && hint.is_some() && !t.key_is(at, key), t.prop(at)?))
        }).flatten();
        if let Some((at, true, _)) = &found { on.adjust_table(|t| t.adopt_key(*at, key)); }
        Ok(match found {
            None => (Raw::Absent, None),
            Some((at, _, Prop::Plain(v))) => (Raw::Plain(v), Some(at)),
            Some((_, _, Prop::Getset(g))) => { let g = *g; (Raw::Getset(g.get, g.set), None) }
        })
    }

    pub(super) fn t_call_getter(&self, on: &Value, getter: &Value) -> Res<Value> {
        if getter.is_nil() { return self.raise(abi::MISSING_FIELD); }
        self.call_value(getter, vec![on.clone()])
    }

    pub(super) fn t_call_setter(&self, on: &Value, setter: &Value, value: Value) -> Res<()> {
        if setter.is_nil() { return self.raise(abi::TYPE); }
        self.call_value(setter, vec![on.clone(), value]).map(drop)
    }

    pub(super) fn t_find(&self, on: &Value, key: &Value, want: Want, depth: u32) -> Res<Option<Value>> {
        if depth > MAX_HOPS { return self.raise(abi::STACK_LIMIT); }
        let Some((kind, _)) = self.t_shape(on) else { return self.t_find_plain(on, key, want) };
        let rules = self.rules();
        let is_fielded = fielded(kind);
        let fields_are_keys = rules.has(Rules::FIELDS_ARE_KEYS);
        let norm = self.t_normal(kind, key)?;
        if want.space == Space::Index {
            if let Some(h) = self.hook(on, Hook::GetIndex) {
                return self.t_through(on, &h, &norm, depth).map(Some);
            }
            if kind == abi::OBJECT {
                if let Some(inner) = self.unboxed(on) { return self.t_find(&inner, key, want, depth + 1); }
            }
        }
        let roles = rules.has(Rules::FIELD_ROLES) && is_fielded && want.space == Space::Field;
        let class_like = roles && kind == abi::CLASS;
        if roles {
            let guard = self.t_guard(on, kind);
            if guard & GUARD_READ != 0 && !want.bare { return self.t_read_override(on, kind, &norm, depth); }
            if guard & GUARD_MEMBERS != 0 {
                if let Some(v) = self.t_data_member(on, kind, &norm)? { return Ok(Some(v)); }
            }
        }
        let own = owns(rules, kind, want.space, &norm);
        if own {
            match self.t_raw(on, kind, &norm)? {
                Raw::Plain(v) if class_like => return self.t_member(on, kind, v, want).map(Some),
                Raw::Plain(v) => return Ok(Some(v)),
                Raw::Getset(get, _) => return self.t_call_getter(on, &get).map(Some),
                Raw::Hole | Raw::Absent => {}
            }
        }
        let inherits = is_fielded
            || (fields_are_keys && rules.has(Rules::PROTOTYPE_FIELD) && on.read_table(|t| !t.proto.is_nil()) == Some(true));
        if inherits {
            if let Some(v) = self.t_inherited(on, kind, &norm, want)? { return Ok(Some(v)); }
        }
        if class_like {
            if let Some(v) = self.t_from_meta(on, &norm)? { return Ok(Some(v)); }
        }
        if (want.space == Space::Field || fields_are_keys) && norm.is_text() {
            if let Some(v) = self.t_builtin(on, &norm, want.call)? { return Ok(Some(v)); }
        }
        if !want.bare {
            if let Some(h) = self.t_missing_hook(on, kind, roles) {
                return self.t_through(on, &h, &norm, depth).map(Some);
            }
        }
        Ok(None)
    }

    /// The function that answers a missing field. A class asks its metaclass.
    fn t_missing_hook(&self, on: &Value, kind: u32, roles: bool) -> Option<Value> {
        if roles && kind == abi::CLASS { return self.t_role(&self.t_holder(on, kind), Hook::GetMissing); }
        self.hook(on, Hook::GetMissing)
    }

    /// A field read the holder of the roles takes over. A missing-field error it raises
    /// falls through to the missing-field hook.
    fn t_read_override(&self, on: &Value, kind: u32, key: &Value, depth: u32) -> Res<Option<Value>> {
        let holder = self.t_holder(on, kind);
        let Some(read) = self.t_role(&holder, Hook::FieldRead) else { return Ok(None) };
        let missing = self.t_missing_hook(on, kind, true);
        match self.call_value(&read, vec![on.clone(), key.clone()]) {
            Ok(v) => Ok(Some(v)),
            Err(EXCEPTION) if missing.is_some() && self.t_pending_is_missing() => {
                self.pending.set(0);
                drop(self.take_raised());
                match missing {
                    Some(h) => self.t_through(on, &h, key, depth).map(Some),
                    None => Ok(None),
                }
            }
            Err(status) => Err(status),
        }
    }

    /// The field by the default procedure of the field roles.
    pub(in crate::managed::dynamic) fn field_bare(&self, on: &Value, name: &Value) -> Res<Option<Value>> {
        self.t_find(on, name, Want { space: Space::Field, call: false, bare: true }, 0)
    }

    /// The result of a hook: a function is called with the receiver and key,
    /// a table is indexed.
    fn t_through(&self, on: &Value, hook: &Value, key: &Value, depth: u32) -> Res<Value> {
        if hook.table_kind().is_some() && !self.is_callable(hook) {
            let want = Want { space: Space::Index, call: false, bare: false };
            return Ok(self.t_find(hook, key, want, depth + 1)?.unwrap_or(Value::NIL));
        }
        self.call_value(hook, vec![on.clone(), key.clone()])
    }

    fn not_indexable<T>(&self, on: &Value, key: &Value) -> Res<T> {
        let shown = self.display_plain(key, false).unwrap_or_default();
        self.raise_with(abi::TYPE, abi::MSG_INDEX, vec![self.kind_name(on), shown])
    }

    fn t_find_plain(&self, on: &Value, key: &Value, want: Want) -> Res<Option<Value>> {
        let rules = self.rules();
        if on.tag() <= abi::HOLE {
            if want.space == Space::Field && key.is_text() {
                if let Some(v) = self.t_builtin(on, key, want.call)? { return Ok(Some(v)); }
            }
            let missing = rules.has(Rules::NIL_IS_EMPTY) || (want.space == Space::Field && rules.has(Rules::FIELD_ROLES));
            return if missing { Ok(None) } else { self.not_indexable(on, key) };
        }
        if on.is_text() && want.space == Space::Index {
            if let Some(i) = int_key(rules, key) {
                let Some(pos) = at(rules.index(), i, self.text_units(on)) else { return Ok(None) };
                return self.text_at(on, pos).map(Some);
            }
        }
        #[cfg(feature = "aot-buffer")]
        if want.space == Space::Index {
            if let (Some(m), Some(i)) = (self.memory_info(on), int_key(rules, key)) { return self.memory_index(&m, i).map(Some); }
        }
        #[cfg(feature = "aot-buffer")]
        if let Some(info) = self.typed_info(on) {
            if want.space == Space::Index {
                if let Some(i) = int_key(rules, key) {
                    return match at(rules.index(), i, self.typed_count(&info)) {
                        Some(pos) => self.typed_read(&info, pos).map(Some),
                        None if info.lenient() => Ok(Some(Value::NIL)),
                        None => self.raise(abi::BOUNDS),
                    };
                }
            }
            if info.proto.table_kind().is_some() {
                if let Some(v) = self.t_find(&info.proto, key, want, 1)? { return Ok(Some(v)); }
            }
        }
        #[cfg(feature = "aot-buffer")]
        if want.space == Space::Index {
            if let (Some(len), Some(i)) = (self.frozen_len(on), int_key(rules, key)) {
                return Ok(at(rules.index(), i, len).and_then(|pos| self.frozen_byte(on, pos)));
            }
        }
        if let Some(fields) = on.with_function(|f| f.fields.clone()) {
            if fields.table_kind().is_some() {
                if let Some(v) = self.t_find(&fields, key, want, 1)? { return Ok(Some(v)); }
            }
            if rules.has(Rules::PROTOTYPE_FIELD) && self.text_of(key).is_some_and(|t| t.bytes() == b"prototype")
                && on.with_function(|f| f.index).is_some()
            {
                return self.t_function_prototype(on, key).map(Some);
            }
        }
        if on.tag() == abi::NATIVE && want.space == Space::Index && !key.is_text() {
            let name = self.state().module.hooks.get(Hook::GetIndex as usize).copied().filter(|&i| i != abi::NONE);
            if let Some(name) = name {
                if let Some(f) = self.raw_get(&self.state().globals, self.constant(name))? {
                    if self.is_callable(&f) {
                        return self.call_value(&f, vec![on.clone(), key.clone()]).map(Some);
                    }
                }
            }
        }
        if want.space == Space::Index && rules.has(Rules::FIELD_ROLES) && !matches!(on.tag(), abi::REF | abi::TEXT | abi::SHORT | abi::NATIVE) {
            return self.not_indexable(on, key);
        }
        if key.is_text() { return self.t_builtin(on, key, want.call); }
        Ok(None)
    }

    /// The `prototype` of a function that has none yet: a fresh object that names the function.
    fn t_function_prototype(&self, on: &Value, key: &Value) -> Res<Value> {
        let proto = self.new_table(Table::new(abi::OBJECT))?;
        let name = self.new_text("constructor")?;
        self.set_field(&proto, &name, on.clone())?;
        let fields = match on.with_function(|f| f.fields.clone()) {
            Some(f) if f.table_kind().is_some() => f,
            _ => {
                let created = self.new_table(Table::new(abi::OBJECT))?;
                let keep = created.clone();
                on.with_function(|f| f.fields = keep);
                created
            }
        };
        self.set_field(&fields, key, proto.clone())?;
        Ok(proto)
    }

    fn t_absent(&self, on: &Value, key: &Value) -> Res<Value> {
        if self.closed_class(on) { return self.absent_class_key(key); }
        let rules = self.rules();
        if key.table_kind() == Some(abi::OBJECT) && (on.is_text() || matches!(on.table_kind(), Some(abi::LIST | abi::TUPLE))) {
            let name = self.new_text("__index_object")?;
            if let Some(f) = self.raw_get(&self.state().globals, &name)? {
                if self.is_callable(&f) { return self.call_value(&f, vec![on.clone(), key.clone()]); }
            }
        }
        if let Some((kind, _)) = self.t_shape(on) {
            if fielded(kind) && !rules.has(Rules::FIELDS_ARE_KEYS) && self.hook(on, Hook::GetIndex).is_none() {
                return self.raise(abi::TYPE);
            }
        }
        if !rules.has(Rules::MISSING_THROWS) { return Ok(Value::NIL); }
        let sequence = on.is_text()
            || self.t_shape(on).is_some_and(|(k, _)| layout(k, rules) == Layout::Positional);
        if sequence && int_key(rules, key).is_some() {
            self.raise_with(abi::BOUNDS, abi::MSG_POSITION, alloc::vec![self.kind_name(on)])
        } else {
            self.missing_key(key)
        }
    }

    /// `on[key]` with the language's rules for absent keys.
    /// Whether nothing can intercept indexing with `hook` on this list or keyed array.
    fn t_unhooked(&self, t: &Table, hook: Hook) -> bool {
        let absent = self.state().module.hooks.get(hook as usize).is_none_or(|h| *h == abi::NONE);
        absent || !self.rules().has(Rules::PROTOTYPE_FIELD) && t.proto.is_nil() && t.linear.is_empty()
    }

    /// An element present in a list, tuple or array part, when the general lookup would find just that.
    #[inline]
    pub(super) fn t_item(&self, on: &Value, key: &Value) -> Option<Value> {
        let index = match key.tag() { abi::INT | abi::INT32 | abi::NUM => key.as_index()?, _ => return None };
        on.read_table(|t| {
            if !matches!(t.kind, abi::LIST | abi::TUPLE | abi::MAP | abi::VALUE) || !self.t_unhooked(t, Hook::GetIndex) { return None; }
            let rules = self.rules();
            let at = item_at(layout(t.kind, rules), rules, t, index)?;
            t.items.get(at).filter(|v| v.tag() != abi::HOLE).cloned()
        })?
    }

    /// Whether a key indexes only the hashed part of this map, unseen by prototypes and hooks: a
    /// number of a map without an array part, or a text that is no symbol and no name of the program.
    fn t_hashes(&self, t: &Table, key: &Value) -> bool {
        let number = matches!(key.tag(), abi::INT | abi::INT32 | abi::NUM) && t.items.is_empty();
        let text = (key.tag() == abi::TEXT && key.word().aux & abi::TEXT_SYMBOL == 0 || key.tag() == abi::SHORT) && self.name_hint(key).is_none();
        (number || text) && t.kind == abi::MAP && t.keys.is_nil()
            && t.proto.is_nil() && t.linear.is_empty() && !self.rules().has(Rules::PROTOTYPE_FIELD)
    }

    /// The value under a number or text in a map, when the general lookup would find just that.
    pub(super) fn t_entry(&self, on: &Value, key: &Value) -> Option<Value> {
        if on.read_table(|t| self.t_hashes(t, key)) != Some(true) { return None; }
        let key = number_key(self.rules(), key);
        let hash = self.hash(&key).ok()?;
        on.read_table(|t| match t.find(hash, |k| same_key(k, &key)) {
            Some(at) => match t.prop(at)? {
                Prop::Plain(v) if v.tag() != abi::HOLE => Some(v.clone()),
                _ => None,
            },
            None => (!self.rules().has(Rules::MISSING_THROWS)).then_some(Value::NIL),
        })?
    }

    /// Whether a text key of this map reaches its entries alone, unseen by prototypes and hooks.
    fn t_plain_map(&self, t: &Table) -> bool {
        t.kind == abi::MAP && t.keys.is_nil() && t.proto.is_nil() && t.linear.is_empty() && !self.rules().has(Rules::PROTOTYPE_FIELD)
    }

    /// The plain value a plain map keeps under a text the program names, where the hint of that
    /// name points, when the general lookup would find just that.
    pub(super) fn t_named_entry(&self, on: &Value, key: &Value) -> Option<Value> {
        if !key.is_text() || key.tag() == abi::TEXT && key.word().aux & abi::TEXT_SYMBOL != 0 { return None; }
        let (_, hint) = self.name_hint(key)?;
        on.read_table(|t| {
            if !self.t_plain_map(t) { return None; }
            t.plain_at(hint.field.get() as usize, key).filter(|v| v.tag() != abi::HOLE)
        })?
    }

    /// Replace the plain value a plain map keeps under a text the program names, where the hint of
    /// that name points. False when the general store must decide.
    pub(super) fn t_set_named_entry(&self, on: &Value, key: &Value, value: &Value) -> bool {
        if value.is_nil() || value.tag() == abi::HOLE || !key.is_text() || key.tag() == abi::TEXT && key.word().aux & abi::TEXT_SYMBOL != 0 { return false; }
        let Some((_, hint)) = self.name_hint(key) else { return false };
        let at = hint.field.get() as usize;
        let open = on.read_table(|t| self.t_plain_map(t) && !t.frozen() && t.plain_at(at, key).is_some_and(|v| v.tag() != abi::HOLE));
        if open != Some(true) { return false; }
        match on.with_table(|t| t.replace_at(at, key, value.clone())) {
            Some(Ok(old)) => { drop(old); true }
            _ => false,
        }
    }

    /// Store a value under a number or text in a map. False when the general store must decide.
    pub(super) fn t_set_entry(&self, on: &Value, key: &Value, value: &Value) -> bool {
        let rules = self.rules();
        if value.is_nil() || on.read_table(|t| !t.frozen() && self.t_hashes(t, key)) != Some(true) { return false; }
        let key = number_key(rules, key);
        // The first element of an array part, and a number that is not one.
        let number = !matches!(key.tag(), abi::TEXT | abi::SHORT);
        if number && (key.as_num().is_none_or(f64::is_nan) || layout(abi::MAP, rules) == Layout::Array && key.as_index() == Some(1)) { return false; }
        let Ok(hash) = self.hash(&key) else { return false };
        let old = on.with_table(|t| {
            if t.find(hash, |k| same_key(k, &key)).and_then(|at| t.prop(at)).is_some_and(|p| !matches!(p, Prop::Plain(_))) { return Old::Full; }
            t.put(hash, &key, Prop::Plain(value.clone()), |k| same_key(k, &key))
        });
        !matches!(old, None | Some(Old::Full))
    }

    /// Replace an element present in a list or array part, or append to an array part. False
    /// when the general store must decide.
    #[inline]
    pub(super) fn t_set_item(&self, on: &Value, key: &Value, value: &Value) -> bool {
        let index = match key.tag() { abi::INT | abi::INT32 | abi::NUM => key.as_index(), _ => None };
        let Some(index) = index.filter(|_| !value.is_nil()) else { return false };
        let old = on.with_table(|t| {
            if !matches!(t.kind, abi::LIST | abi::MAP | abi::VALUE) || t.frozen() || !self.t_unhooked(t, Hook::SetIndex) { return None; }
            let rules = self.rules();
            let lay = layout(t.kind, rules);
            if let Some(at) = item_at(lay, rules, t, index) {
                let kind = t.kind;
                let slot = t.items.get_mut(at).filter(|v| v.tag() != abi::HOLE)?;
                let value = kept_kind(rules, kind, slot, value.clone());
                return Some(core::mem::replace(slot, value));
            }
            if t.kind == abi::VALUE { return None; }
            let next = lay == Layout::Array && index == t.items.len() as i64 + 1 && t.map.is_empty() && t.proto.is_nil();
            if !next || t.items.try_reserve(1).is_err() { return None; }
            t.items.push(value.clone());
            Some(Value::NIL)
        });
        matches!(old, Some(Some(_)))
    }

    pub fn get(&self, on: &Value, key: &Value) -> Res<Value> {
        match self.t_find(on, key, Want { space: Space::Index, call: false, bare: false }, 0)? {
            Some(v) => Ok(v),
            None => self.t_absent(on, key),
        }
    }

    pub fn lookup(&self, on: &Value, name: &Value) -> Res<Option<Value>> {
        self.t_find(on, name, Want { space: Space::Field, call: false, bare: false }, 0)
    }

    pub(super) fn missing_key<T>(&self, key: &Value) -> Res<T> {
        let shown = self.display_plain(key, true).unwrap_or_default();
        *self.state().culprit.borrow_mut() = key.clone();
        self.raise_with(abi::MISSING_KEY, abi::MSG_KEY, vec![shown])
    }

    pub(in crate::managed::dynamic) fn missing_field<T>(&self, on: &Value, name: &Value) -> Res<T> {
        let shown = self.display_plain(name, false).unwrap_or_default();
        if self.rules().has(Rules::FIELD_ROLES) {
            let class = self.t_class_label(on);
            let variant = if on.table_kind() == Some(abi::CLASS) { abi::MSG_CLASS_FIELD } else { abi::MSG_FIELD };
            return self.raise_with(abi::MISSING_FIELD, variant, vec![class, shown]);
        }
        self.raise_with(abi::MISSING_FIELD, abi::MSG_FIELD, vec![self.kind_name(on), shown])
    }

    pub(super) fn missing_name<T>(&self, name: &Value) -> Res<T> {
        let shown = self.display_plain(name, false).unwrap_or_default();
        self.raise_with(abi::MISSING_NAME, abi::MSG_NAME, vec![shown])
    }

    /// Reading a key a class lacks, in the languages whose classes are closed.
    fn closed_class(&self, on: &Value) -> bool {
        on.table_kind() == Some(abi::CLASS) && super::super::library::strict_calls(self)
    }

    fn absent_class_key<T>(&self, key: &Value) -> Res<T> {
        let text = if key.is_text() {
            alloc::format!("this class does not have a key named '{}'", self.display_plain(key, false).unwrap_or_default())
        } else {
            alloc::format!("cannot index class with a {}", self.kind_name(key))
        };
        self.detail(abi::MISSING_FIELD, &text)
    }

    pub fn field(&self, on: &Value, name: &Value) -> Res<Value> { self.t_field(on, name, false) }

    /// The field `name` as the program reads it: a global function of the language may answer for a field that
    /// nothing else has.
    pub(super) fn t_read(&self, on: &Value, name: &Value, called: bool) -> Res<Value> {
        if self.state().module.hooks[Hook::Absent as usize] == abi::NONE { return self.t_field(on, name, called); }
        if let Some(v) = self.t_find(on, name, Want { space: Space::Field, call: called, bare: false }, 0)? {
            if v.tag() != abi::HOLE { return Ok(v); }
        }
        match self.global_by_role(Hook::Absent)? {
            Some(function) => self.call_value(&function, vec![on.clone(), name.clone()]),
            None => self.missing_field(on, name),
        }
    }

    /// The field `name`. With `called` it is only called with `on` as its receiver.
    pub(super) fn t_field(&self, on: &Value, name: &Value, called: bool) -> Res<Value> {
        match self.t_find(on, name, Want { space: Space::Field, call: called, bare: false }, 0)? {
            Some(v) => Ok(v),
            None if self.closed_class(on) => self.absent_class_key(name),
            None if self.rules().has(Rules::MISSING_THROWS) => self.missing_field(on, name),
            None => Ok(Value::NIL),
        }
    }

    /// The function a method call on `on` runs. The receiver is passed first.
    pub(super) fn t_method(&self, on: &Value, name: &Value) -> Res<Value> {
        match self.t_find(on, name, Want { space: Space::Field, call: true, bare: false }, 0)? {
            Some(v) => Ok(v),
            None if self.closed_class(on) => self.absent_class_key(name),
            None if self.rules().has(Rules::MISSING_THROWS) => self.missing_field(on, name),
            None => Ok(Value::NIL),
        }
    }

    pub fn raw_get(&self, on: &Value, key: &Value) -> Res<Option<Value>> {
        let Some((kind, _)) = self.t_shape(on) else { return Ok(None) };
        let norm = self.t_normal(kind, key)?;
        Ok(match self.t_raw(on, kind, &norm)? {
            Raw::Plain(v) => Some(v),
            _ => None,
        })
    }

    /// The global named by a constant, read at the position it was last found at, with the address
    /// of its value where an entry holds it (else 0) and whether a store may replace that value in
    /// place. The key there is compared by identity, so a moved or removed entry misses.
    pub(super) fn global_at_hint(&self, constant: u32) -> Option<(Value, u64, bool)> {
        let state = self.state();
        let position = state.module.hints.get(constant as usize)?.global.get() as usize;
        let name = self.constant(constant);
        state.globals.read_table(|t| match t.plain_entry_at(position, name) {
            Some(v) => Some((v.clone(), core::ptr::from_ref(v) as usize as u64, t.replaceable())),
            None => t.plain_at(position, name).map(|v| (v, 0, false)),
        })?.filter(|(v, _, _)| v.tag() != abi::HOLE)
    }

    /// Replace the value of the plain global the constant `constant` names, at the position it was
    /// last found at, where that changes no more than the value. Gives the value back otherwise.
    pub(super) fn replace_global(&self, constant: u32, value: Value) -> Result<(), Value> {
        let state = self.state();
        let Some(position) = state.module.hints.get(constant as usize).map(|h| h.global.get() as usize) else { return Err(value) };
        if value.is_nil() && self.rules().has(Rules::NIL_REMOVES) { return Err(value); }
        state.globals.replace_plain_at(position, self.constant(constant), value).map(drop)
    }

    /// Keep where the value of the global that constant `constant` names is, `cell`, for compiled
    /// code, until the globals change. With `replaces` it may replace that value there.
    pub(super) fn keep_global(&self, constant: u32, cell: u64, replaces: bool) {
        let writes = table::writes();
        if writes >= u32::MAX - 1 { return; }
        let state = self.state();
        let mut sites = state.global_sites.borrow_mut();
        let at = constant as usize;
        if sites.len() <= at {
            let more = at + 1 - sites.len();
            if sites.try_reserve(more).is_err() { return; }
            sites.resize_with(at + 1, GlobalSite::default);
        }
        sites[at] = GlobalSite { cell, writes, replaces: u32::from(replaces) };
        state.activations.set_globals(&sites);
    }

    /// Remember where a constant's global is.
    pub(super) fn hint_global(&self, constant: u32) {
        let state = self.state();
        if state.module.hints.get(constant as usize).is_none_or(|h| h.global.get() != u32::MAX) { return; }
        let name = self.constant(constant);
        let (Some(me), Ok((hash, None))) = (state.globals.handle(), self.t_hashing(&state.globals, name)) else { return };
        let found = state.globals.with_table(|t| {
            let at = t.find(hash, |k| self.t_same(me, k, name))?;
            if name.is_text() { t.adopt_key(at, name); }
            Some(at)
        }).flatten();
        if let (Some(p), Some(hint)) = (found, state.module.hints.get(constant as usize)) { hint.global.set(p as u32); }
    }

    pub fn raw_set(&self, on: &Value, key: Value, value: Value) -> Res<()> {
        let Some((kind, locked)) = self.t_shape(on) else { return self.raise(abi::TYPE) };
        if locked { return self.raise(abi::TYPE); }
        let norm = self.t_normal(kind, &key)?;
        self.t_store(on, kind, &norm, value)
    }

    /// Store under a normalized key, ignoring accessors and hooks.
    pub(super) fn t_store(&self, on: &Value, kind: u32, key: &Value, value: Value) -> Res<()> {
        let rules = self.rules();
        if kind == abi::CLASS && rules.has(Rules::FIELD_ROLES) { self.t_note_class_store(on, key, &value); }
        let lay = layout(kind, rules);
        let removes = rules.has(Rules::NIL_REMOVES) && value.is_nil();
        let mut value = value;
        if lay != Layout::Hashed {
            if let Some(i) = int_key(rules, key) {
                let (policy, sparse) = (rules.index(), rules.has(Rules::SPARSE_LISTS));
                let placed = on.with_table(|t| match lay {
                    Layout::Positional => match slot_for_write(policy, i, t.items.len()) {
                        Some(pos) => t.item_place(pos, value, sparse),
                        None => Placed::Bounds(value),
                    },
                    _ => t.array_place(i, value, removes),
                });
                match placed {
                    None => return self.raise(abi::TYPE),
                    Some(Placed::Done(old)) => {
                        drop(old);
                        return if lay == Layout::Array { self.t_migrate(on) } else { Ok(()) };
                    }
                    Some(Placed::Full) => return self.exhausted(),
                    Some(Placed::Bounds(_)) => return self.raise(abi::BOUNDS),
                    Some(Placed::Elsewhere(v)) => value = v,
                }
            }
        }
        let Some(me) = on.handle() else { return self.raise(abi::TYPE) };
        if let Some((_, hint)) = self.name_hint(key).filter(|_| !removes) {
            match on.with_table(|t| t.replace_at(hint.field.get() as usize, key, value)) {
                None => return self.raise(abi::TYPE),
                Some(Ok(old)) => { drop(old); return Ok(()); }
                Some(Err(v)) => value = v,
            }
        }
        let (hash, stored) = self.t_hashing(on, key)?;
        let absent = || on.read_table(|t| t.find(hash, |k| self.t_same(me, k, key)).is_none()) == Some(true);
        if !removes && stored.is_none() && self.name_hint(key).is_some() && absent() {
            value = match self.t_grow(on, key, hash, value)? {
                Ok(()) => return Ok(()),
                Err(v) => v,
            };
        }
        let key = stored.as_ref().unwrap_or(key);
        let prop = (!removes).then(|| Prop::Plain(value));
        let old = on.with_table(|t| match prop {
            None => t.take(hash, |k| self.t_same(me, k, key)).map_or(Old::Nothing, Old::Entry),
            Some(p) => t.put(hash, key, p, |k| self.t_same(me, k, key)),
        });
        match old {
            None => self.raise(abi::TYPE),
            Some(Old::Full) => self.exhausted(),
            Some(_) => Ok(()),
        }
    }

    /// The empty shape the tables of `kind` grow their fields from, when they do.
    pub(in crate::managed::dynamic) fn t_root(&self, kind: u32) -> Option<&alloc::rc::Rc<Shape>> {
        let roots = &self.state().roots;
        match kind { abi::MAP => Some(&roots[0]), abi::OBJECT => Some(&roots[1]), _ => None }
    }

    /// Store the new plain field `key`, a name of the program of hash `hash` that `on` does not hold,
    /// in one more slot of the shape `on` grows, when it may. Gives the value back otherwise.
    fn t_grow(&self, on: &Value, key: &Value, hash: u64, value: Value) -> Res<Result<(), Value>> {
        let Some(kind) = on.read_table(|t| (t.fixed.is_none() && t.map.is_empty()).then_some(t.kind)) else { return Ok(Err(value)) };
        let spare = match kind.and_then(|k| self.t_root(k)) {
            Some(root) => match Fixed::grown(root, FIRST_ROOM) {
                Some(f) => Some(f),
                None => return Ok(Err(value)),
            },
            None => None,
        };
        let mut value = Some(value);
        let grown = on.with_table(|t| {
            if let Some(f) = spare { t.use_fixed(f); }
            match t.grow(key, hash, value.take()?) {
                Ok(()) => Some(()),
                Err(v) => { value = Some(v); None }
            }
        }).flatten();
        Ok(match (grown, value) {
            (Some(()), _) => Ok(()),
            (None, v) => Err(v.unwrap_or(Value::NIL)),
        })
    }

    /// Move the keys that now continue the array part out of the hashed part.
    fn t_migrate(&self, on: &Value) -> Res<()> {
        loop {
            let Some((hashed, len)) = on.with_table(|t| (t.entries() != 0, t.items.len())) else { return Ok(()) };
            if !hashed { return Ok(()); }
            let next = Value::int(len as i64 + 1);
            let hash = self.hash(&next)?;
            let moved = on.with_table(|t| -> Result<bool, Full> {
                let Some(pos) = t.find(hash, |k| k.same(&next)) else { return Ok(false) };
                if !matches!(t.prop(pos), Some(Prop::Plain(_))) { return Ok(false); }
                t.items.try_reserve(1).map_err(|_| Full)?;
                if let Some(Prop::Plain(v)) = t.take(hash, |k| k.same(&next)).map(|e| e.val) { t.items.push(v); }
                Ok(true)
            });
            match moved {
                Some(Ok(true)) => {}
                Some(Err(Full)) => return self.exhausted(),
                _ => return Ok(()),
            }
        }
    }

    /// A key the caller must not write: NIL and NaN cannot index a table that removes on NIL.
    fn t_valid_key(&self, key: &Value) -> Res<()> {
        if self.rules().has(Rules::NIL_REMOVES) && (key.is_nil() || key.as_num().is_some_and(f64::is_nan)) {
            return self.detail(abi::TYPE, if key.is_nil() { "table index is nil" } else { "table index is NaN" });
        }
        Ok(())
    }

    pub fn set(&self, on: &Value, key: Value, value: Value) -> Res<()> {
        self.t_assign(on, key, value, Space::Index, 0)
    }

    /// The field `name` of `on` as the program reads it, or None when it has none.
    pub(in crate::managed::dynamic) fn t_field_opt(&self, on: &Value, name: &Value) -> Res<Option<Value>> {
        let found = self.t_find(on, name, Want { space: Space::Field, call: false, bare: false }, 0)?;
        Ok(found.filter(|v| v.tag() != abi::HOLE))
    }

    /// Whether a name of `on`, a table of `kind`, that has a value in a fixed slot reads as that
    /// value: an own field answers before its classes do, and a map gives its own keys.
    pub(in crate::managed::dynamic) fn t_slots_answer(&self, on: &Value, kind: u32) -> bool {
        match kind {
            abi::MAP => true,
            abi::OBJECT | abi::VALUE if !self.rules().has(Rules::FIELD_ROLES) => true,
            abi::OBJECT => self.t_guard(on, abi::OBJECT) & (GUARD_READ | GUARD_MEMBERS) == 0,
            _ => false,
        }
    }

    /// A new table of `kind` holding the `count` pairs `pair` gives, on the lasting shape their
    /// keys reach in order, as storing them one by one would end. None when a key is no name of the
    /// program or repeats, or a value would remove its key.
    pub(in crate::managed::dynamic) fn t_new_shaped(
        &self, kind: u32, count: usize, pair: impl Fn(usize) -> (Value, Value),
    ) -> Res<Option<Value>> {
        let removes = self.rules().has(Rules::NIL_REMOVES);
        let mut slots = Vec::new();
        if slots.try_reserve_exact(count).is_err() { return self.exhausted(); }
        // A literal starting with the name the last one of this kind started with often repeats its
        // layout: its keys are then the names of that shape, in order.
        let first = (count > 0).then(|| self.name_hint(&pair(0).0).map(|(_, hint)| hint)).flatten();
        let kept = first.and_then(|hint| hint.literal.borrow().as_ref().filter(|(k, s)| *k == kind && s.names.len() == count).map(|(_, s)| s.clone()));
        if let Some(shape) = kept {
            for (i, name) in shape.names.iter().enumerate() {
                let (key, value) = pair(i);
                if !name.same(&key) || removes && value.is_nil() { break; }
                slots.push(value);
            }
            if slots.len() == count {
                return self.new_table_with(kind, |t| t.use_fixed(Fixed::filled(shape, slots))).map(Some);
            }
            slots.clear();
        }
        let Some(mut shape) = self.t_root(kind).cloned() else { return Ok(None) };
        for i in 0..count {
            let (key, value) = pair(i);
            let Some((_, hint)) = self.name_hint(&key) else { return Ok(None) };
            if removes && value.is_nil() { return Ok(None); }
            // The step an add of this name took last, which literals of one layout repeat.
            let from = Rc::as_ptr(&shape) as usize as u64;
            let known = hint.step.borrow().as_ref().filter(|(at, _)| *at == from).map(|(_, next)| next.clone());
            shape = match known {
                Some(next) => next,
                None => {
                    if shape.names.iter().any(|n| n.same(&key)) { return Ok(None); }
                    let Some(next) = shape.with(&key, hint.hash) else { return Ok(None) };
                    *hint.step.borrow_mut() = Some((from, next.clone()));
                    next
                }
            };
            slots.push(value);
        }
        if let Some(hint) = first { *hint.literal.borrow_mut() = Some((kind, shape.clone())); }
        self.new_table_with(kind, |t| t.use_fixed(Fixed::filled(shape, slots))).map(Some)
    }

    /// The lasting shape tables of `kind` reach by getting fields named `names` in this order.
    pub(in crate::managed::dynamic) fn t_shape_of(&self, kind: u32, names: &[Value]) -> Option<Rc<Shape>> {
        let mut shape = self.t_root(kind)?.clone();
        for name in names {
            let hash = self.hash(name).ok()?;
            shape = shape.with(name, hash)?;
        }
        Some(shape)
    }

    /// `on.name`, for the constant `name`, when its hint points at a plain field of `on`, or of the
    /// tables that answer for the fields `on` lacks, and nothing answers a read before those do.
    pub(super) fn t_read_hinted(&self, on: &Value, name: &Value) -> Option<Value> {
        self.t_read_site(on, name).map(|(v, _)| v)
    }

    /// [`Context::t_read_site`], with the number of prototypes the lookup went through.
    pub(super) fn t_read_site(&self, on: &Value, name: &Value) -> Option<(Value, Option<(u64, u32)>)> {
        self.t_read_hops(on, name).map(|(v, site, _)| (v, site))
    }

    /// The method `on.name` from the cache of site `site`, and whether the receiver is passed,
    /// when the cache holds for `on`.
    pub(super) fn method_at_site(&self, site: usize, on: &Value) -> Option<(Value, bool)> {
        let changes = table::changes();
        if changes == u32::MAX { return None; }
        let (shape, proto) = on.read_table(|t| site_key(t, on))??;
        let sites = self.state().methods.borrow();
        let s = sites.get(site)?;
        (s.shape == shape && s.changes == changes && s.proto.handle() == proto).then(|| (s.function.clone(), s.passes != 0))
    }

    /// Look `on.name` up for method call site `site`, and cache what it finds when that came
    /// from a prototype through plain fields alone.
    pub(super) fn t_method_for_site(&self, site: usize, on: &Value, name: &Value) -> Option<Value> {
        let (function, hops, through_hooks) = match self.t_read_hops(on, name) {
            Some((function, _, hops)) => (function, hops, true),
            None => (self.t_class_method(on, name)?, 1, false),
        };
        // An own field holds for this receiver alone, which only a class is kept as.
        if hops > 0 || on.table_kind() == Some(abi::CLASS) {
            self.keep_method(site, on, &function, true, |l| if through_hooks { l.t_watch_lookup(on, hops) } else { l.t_watch_classes(on) });
        }
        Some(function)
    }

    /// The own field `name` of the object `on`, read through roles, kept for site `site` as the slot
    /// of its shape: while the classes the read went through stay as they are, their holder takes
    /// over no reads and has no members, so every object of that shape and prototype answers with
    /// the field in that slot first.
    pub(super) fn t_field_for_site(&self, site: usize, on: &Value, name: &Value) -> Option<Value> {
        let (_, hint) = self.name_hint(name)?;
        if on.table_kind() != Some(abi::OBJECT) || self.t_guard(on, abi::OBJECT) & (GUARD_READ | GUARD_MEMBERS) != 0 { return None; }
        let me = on.handle()?;
        let (value, at) = on.read_table(|t| {
            if !t.shaped_alone() { return None; }
            let hinted = hint.field.get() as usize;
            let at = if t.plain_at(hinted, name).is_some() { hinted } else { t.find(hint.hash, |k| self.t_same(me, k, name))? };
            t.shape_at(at)?;
            Some((t.plain_at(at, name)?, at))
        })??;
        hint.field.set(at as u32);
        if value.tag() == abi::HOLE { return None; }
        self.keep_record(site, on, &Value::NIL, false, at as u32 + 1, |l| l.t_watch_classes(on));
        Some(value)
    }

    /// The library method `name` of a container of the library shape, kept for call site `site`.
    /// Such a container has no field of that name and inherits nothing, in every language.
    pub(super) fn t_library_for_site(&self, site: usize, on: &Value, name: &Value) -> Option<Value> {
        let keys = self.rules().has(Rules::FIELDS_ARE_KEYS);
        if !name.is_text() || !table::library_shape(on.read_table(|t| t.direct.shape)?, keys) { return None; }
        let id = self.t_method_word(on, name).ok()?.filter(|word| word & abi::PROPERTY == 0)?;
        let native = Word::native(id);
        let method = Value::plain(Word { bits: native.bits | abi::NATIVE_METHOD, ..native });
        self.keep_method(site, on, &method, true, |_| true);
        Some(method)
    }

    /// The library shape of the container `on`, when its field `name` is its length.
    pub(super) fn t_library_length(&self, on: &Value, name: &Value) -> Option<u64> {
        let shape = on.read_table(|t| t.direct.shape)?;
        if !name.is_text() || !table::library_shape(shape, self.rules().has(Rules::FIELDS_ARE_KEYS)) { return None; }
        (self.t_method_word(on, name).ok()?? == Intrinsic::Length as u32 | abi::PROPERTY).then_some(shape)
    }

    /// Keep what a method call on the class `on` itself read, `found`, when that is the plain
    /// field the class or a base holds and no role or member takes the read over.
    pub(super) fn keep_class_method(&self, site: usize, on: &Value, name: &Value, found: &Value) {
        if on.table_kind() != Some(abi::CLASS) || self.t_guard(on, abi::CLASS) & (GUARD_READ | GUARD_MEMBERS) != 0 { return; }
        let Ok(hash) = self.hash(name) else { return };
        if !matches!(self.t_walk(on, |c| Ok(self.t_own_prop(c, name, hash))), Ok(Some(Prop::Plain(v))) if v.same(found)) { return; }
        self.keep_method(site, on, found, false, |l| {
            watch_table(&l.t_holder(on, abi::CLASS));
            l.t_watch_classes(on)
        });
    }

    /// Keep `function` as what site `site` finds for receivers like `on`, after `watch` marked the
    /// tables the lookup read. A receiver whose shape names its fields stands for all of that shape
    /// and prototype, a class for itself alone; nothing is kept for other receivers.
    pub(super) fn keep_method(&self, site: usize, on: &Value, function: &Value, passes: bool, watch: impl FnOnce(&Self) -> bool) {
        self.keep_record(site, on, function, passes, 0, watch);
    }

    /// [`Context::keep_method`], with the record's `slot`.
    fn keep_record(&self, site: usize, on: &Value, function: &Value, passes: bool, slot: u32, watch: impl FnOnce(&Self) -> bool) {
        let Some((shape, _)) = on.read_table(|t| site_key(t, on)).flatten() else { return };
        let proto = if shape == 0 { on.clone() } else { on.read_table(|t| t.proto.clone()).unwrap_or(Value::NIL) };
        if shape == 0 { watch_table(on); }
        if !watch(self) { return; }
        let changes = table::changes();
        if changes == u32::MAX { return; }
        let key = if shape == 0 { 0 } else { table::proto_key(&proto) };
        let state = self.state();
        let mut sites = state.methods.borrow_mut();
        if sites.len() <= site {
            let more = site + 1 - sites.len();
            if sites.try_reserve(more).is_err() { return; }
            sites.resize_with(site + 1, MethodSite::default);
        }
        let record = MethodSite { shape, key, function: function.clone(), changes, passes: u32::from(passes), proto, slot, ..MethodSite::default() };
        let old = core::mem::replace(&mut sites[site], record);
        state.activations.set_methods(&sites);
        drop(sites);
        drop(old);
    }

    /// The plain function an object without a field of that name finds on its classes, as
    /// [`Context::t_method`] would without roles. None for anything else.
    fn t_class_method(&self, on: &Value, name: &Value) -> Option<Value> {
        if self.rules().has(Rules::FIELD_ROLES) || on.table_kind() != Some(abi::OBJECT) { return None; }
        if !matches!(self.t_raw(on, abi::OBJECT, name).ok()?, Raw::Absent) { return None; }
        let hash = self.hash(name).ok()?;
        match self.t_walk_from(on, |c| Ok(self.t_own_prop(c, name, hash))).ok()?? {
            Prop::Plain(v) => Some(v),
            Prop::Getset(_) => None,
        }
    }

    /// Mark the classes of `on`, so their changes count.
    pub(super) fn t_watch_classes(&self, on: &Value) -> bool {
        let Ok(chain) = self.t_chain(on) else { return false };
        for c in chain.iter().skip(1) { watch_table(c); }
        true
    }

    /// Mark the tables that constructing `object` as an instance of `class` read: the class, its
    /// ancestors and those of the object. False when one of them has no chain.
    pub(in crate::managed::dynamic) fn t_watch_construction(&self, class: &Value, object: &Value) -> bool {
        watch_table(class);
        self.t_watch_classes(class) && self.t_watch_classes(object)
    }

    /// Mark the tables a lookup through `hops` prototypes from `on` read, so their changes count.
    fn t_watch_lookup(&self, on: &Value, hops: usize) -> bool {
        let mut cur = on.clone();
        for hop in 0..=hops {
            let Ok(chain) = self.t_chain(&cur) else { return false };
            for (i, t) in chain.iter().enumerate() {
                if i > 0 || hop > 0 { watch_table(t); }
            }
            if hop == hops { break; }
            let Some(next) = self.hook(&cur, Hook::GetMissing) else { return false };
            cur = next;
        }
        true
    }

    /// [`Context::t_read_hinted`], with the shape and slot that every table of that shape holds the
    /// field in, when it is an own field in a slot.
    fn t_read_hops(&self, on: &Value, name: &Value) -> Option<(Value, Option<(u64, u32)>, usize)> {
        let (_, hint) = self.name_hint(name)?;
        let rules = self.rules();
        let at = hint.field.get() as usize;
        // Hooks live on the prototypes only, and no kind takes a field through its roles.
        let chains = !rules.has(Rules::FIELD_ROLES) && !rules.has(Rules::PROTOTYPE_FIELD);
        let roles = rules.has(Rules::FIELD_ROLES);
        // Through roles, an object's own field still answers first when its holder takes over no
        // reads and has no members. That can change with the holder, so no site keeps it.
        let open = roles && on.read_table(|t| t.kind == abi::OBJECT) == Some(true)
            && self.t_guard(on, abi::OBJECT) & (GUARD_READ | GUARD_MEMBERS) == 0;
        let mut cur = on.clone();
        for hop in 0..MAX_HOPS {
            let me = cur.handle()?;
            let own = cur.read_table(|t| {
                let through = roles && fielded(t.kind);
                if through && !(open && hop == 0) || !owns(rules, t.kind, Space::Field, name) { return Err(()); }
                // As for writes, a miss at the hint looks the field up and moves the hint.
                let found = match t.plain_at(at, name) {
                    Some(v) => Some((v, at)),
                    None => match t.find(hint.hash, |k| self.t_same(me, k, name)) {
                        Some(p) => match t.prop(p) {
                            Some(Prop::Plain(v)) => { hint.field.set(p as u32); Some((v, p)) }
                            _ => return Err(()),
                        },
                        None => None,
                    },
                };
                if let Some((v, at)) = found {
                    let site = t.shape_at(at).filter(|_| hop == 0 && !through).map(|shape| (shape, at as u32));
                    return if v.tag() == abi::HOLE { Err(()) } else { Ok(Some((v, site, hop as usize))) };
                }
                if !chains || fielded(t.kind) { return Err(()); }
                Ok(None)
            })?.ok()?;
            if own.is_some() { return own; }
            if self.t_method_word(&cur, name).ok()?.is_some() { return None; }
            let next = self.hook(&cur, Hook::GetMissing)?;
            if next.table_kind().is_none() || self.is_callable(&next) { return None; }
            cur = next;
        }
        None
    }

    /// Replace the plain own field `on.name`, for the constant `name`, where its hint points and
    /// the write goes straight to it. Gives the value back otherwise. On a replaced value, gives
    /// the shape and slot that every table of that shape holds the field in.
    pub(super) fn t_write_site(&self, on: &Value, name: &Value, value: Value) -> Result<Option<(u64, u32)>, Value> {
        let Some((_, hint)) = self.name_hint(name) else { return Err(value) };
        let Some(me) = on.handle() else { return Err(value) };
        let rules = self.rules();
        if value.is_nil() && rules.has(Rules::NIL_REMOVES) { return Err(value); }
        // A new field of a table without prototypes meets no hook, where hooks live on those.
        let adds = !rules.has(Rules::FIELD_ROLES) && !rules.has(Rules::PROTOTYPE_FIELD);
        let roles = rules.has(Rules::FIELD_ROLES);
        // As for reads: an own field of an object whose holder takes over no writes and has no members.
        let open = roles && on.read_table(|t| t.kind == abi::OBJECT) == Some(true)
            && self.t_guard(on, abi::OBJECT) & (GUARD_WRITE | GUARD_MEMBERS) == 0;
        // The first field of a table that grows its fields from a root shape takes one more slot of it.
        let root = on.read_table(|t| (t.fixed.is_none() && t.map.is_empty()).then(|| self.t_root(t.kind)).flatten()).flatten();
        let mut spare = root.filter(|_| adds).and_then(|root| Fixed::grown(root, FIRST_ROOM));
        let mut value = Some(value);
        let mut site = None;
        let done = on.with_table(|t| {
            let through = roles && fielded(t.kind);
            let direct = !t.frozen() && !matches!(t.kind, abi::TUPLE | abi::CLASS | abi::VALUE | abi::LIST)
                && (!through || open) && owns(rules, t.kind, Space::Field, name);
            if !direct { return None; }
            // The hint names where the field of that name was found last, in whichever table: on a
            // miss the field is looked up, and the hint follows it.
            let hinted = hint.field.get() as usize;
            let (at, v) = match t.replace_at(hinted, name, value.take()?) {
                Ok(old) => (Some(hinted), Ok(old)),
                Err(v) => match t.find(hint.hash, |k| self.t_same(me, k, name)) {
                    Some(p) => { hint.field.set(p as u32); (Some(p), t.replace_at(p, name, v)) }
                    None => (None, Err(v)),
                },
            };
            match v {
                Ok(old) => {
                    site = at.and_then(|at| t.shape_at(at).filter(|_| !through).map(|shape| (shape, at as u32)));
                    Some(Old::Prop(Prop::Plain(old)))
                }
                Err(v) if at.is_none() && adds && !fielded(t.kind) && t.proto.is_nil() && t.linear.is_empty() => match {
                    if let Some(f) = spare.take().filter(|_| t.fixed.is_none() && t.map.is_empty()) { t.use_fixed(f); }
                    t.grow(name, hint.hash, v)
                } {
                    Ok(()) => {
                        hint.field.set(t.count().saturating_sub(1) as u32);
                        Some(Old::Nothing)
                    }
                    // A table without fields yet gets its shape on the general path.
                    Err(v) if t.fixed.is_none() && t.map.is_empty() || !t.map.try_reserve(1) => { value = Some(v); None }
                    Err(v) => Some(t.put(hint.hash, name, Prop::Plain(v), |k| self.t_same(me, k, name))),
                },
                Err(v) => { value = Some(v); None }
            }
        }).flatten();
        match (done, value) {
            (Some(old), _) => { drop(old); Ok(site) }
            (None, Some(v)) => Err(v),
            (None, None) => Err(Value::NIL),
        }
    }

    /// Add the field `name` to the object `on` in one step, where the last add of that name that
    /// [`Context::t_add_known`] found plain went from the shape `on` has, to an object of the same
    /// prototype, and nothing that add read changed since. The shape it led to holds the name, so
    /// the one `on` has does not. Gives the value back otherwise.
    pub(super) fn t_add_step(&self, on: &Value, name: &Value, value: Value) -> Result<(), Value> {
        let Some((_, hint)) = self.name_hint(name) else { return Err(value) };
        let step = hint.step.borrow();
        let Some((before, after)) = step.as_ref() else { return Err(value) };
        let adds = hint.adds.borrow();
        let changes = table::changes();
        if adds.1 || adds.0.is_nil() || adds.2 != changes || changes == u32::MAX || value.tag() == abi::HOLE {
            return Err(value);
        }
        if value.is_nil() && self.rules().has(Rules::NIL_REMOVES) { return Err(value); }
        let mut value = Some(value);
        let slot = on.add_to_table(|t| {
            let plain = t.kind == abi::OBJECT && t.flags & (CLOSED | READONLY | SEALED) == 0 && !t.frozen() && t.map.is_empty()
                && t.hidden.is_empty() && t.weak == 0 && t.keys.is_nil() && t.proto.handle() == adds.0.handle();
            if !plain { return None; }
            match &t.fixed {
                Some(f) if Rc::as_ptr(&f.shape) as usize as u64 == *before => {}
                None => {
                    let root = self.t_root(abi::OBJECT).filter(|root| Rc::as_ptr(root) as usize as u64 == *before)?;
                    t.fixed = Some(Fixed::grown(root, FIRST_ROOM)?);
                }
                _ => return None,
            }
            let f = t.fixed.as_mut()?;
            f.slots.try_reserve(1).ok()?;
            f.slots.push(value.take()?);
            f.shape = after.clone();
            Some(f.slots.len() - 1)
        });
        match slot {
            Some(slot) => { hint.field.set(slot as u32); Ok(()) }
            None => Err(value.unwrap_or(Value::NIL)),
        }
    }

    /// Add the field `name` to the object `on` with a plain store, where adding that name to an
    /// object of this prototype was found to be one, with nothing that lookup read changed since.
    /// Gives the value back otherwise.
    pub(super) fn t_add_known(&self, on: &Value, name: &Value, value: Value) -> Result<Res<()>, Value> {
        let Some((_, hint)) = self.name_hint(name) else { return Err(value) };
        let Some(me) = on.handle() else { return Err(value) };
        let own = on.read_table(|t| {
            (t.kind == abi::OBJECT && !t.frozen() && t.find(hint.hash, |k| self.t_same(me, k, name)).is_none())
                .then(|| (t.proto.clone(), t.flags & CLOSED != 0))
        });
        let Some((proto, closed)) = own.flatten() else { return Err(value) };
        // Only roles let a closed object take a field: the one its class declares.
        if closed && !self.rules().has(Rules::FIELD_ROLES) { return Err(value); }
        let before = on.read_table(|t| match &t.fixed {
            Some(f) => Some(Rc::as_ptr(&f.shape) as usize as u64),
            None => self.t_root(t.kind).map(|root| Rc::as_ptr(root) as usize as u64),
        }).flatten();
        let changes = table::changes();
        if changes == u32::MAX { return Err(value); }
        let known = {
            let seen = hint.adds.borrow();
            !seen.0.is_nil() && seen.0.handle() == proto.handle() && seen.1 == closed && seen.2 == changes
        };
        if !known {
            if !matches!(self.t_plain_add(on, name), Ok(true)) || !self.t_watch_classes(on) { return Err(value); }
            let old = hint.adds.replace((proto, closed, table::changes()));
            drop(old);
        }
        let mut value = value;
        if !(value.is_nil() && self.rules().has(Rules::NIL_REMOVES)) {
            value = match self.t_grow(on, name, hint.hash, value) {
                Ok(Ok(())) => {
                    if !closed {
                        let after = on.read_table(|t| t.fixed.as_ref().map(|f| f.shape.clone())).flatten();
                        if let (Some(before), Some(after)) = (before, after) { drop(hint.step.replace(Some((before, after)))); }
                    }
                    return Ok(Ok(()));
                }
                Ok(Err(v)) => v,
                Err(status) => return Ok(Err(status)),
            };
        }
        Ok(self.t_store(on, abi::OBJECT, name, value))
    }

    /// Whether adding the absent field `name` to the object `on` is a plain store under roles: no
    /// role, member, setter or hook takes it over, the object may grow, and the name is no prototype.
    fn t_plain_add(&self, on: &Value, name: &Value) -> Res<bool> {
        if self.t_guard(on, abi::OBJECT) & (GUARD_WRITE | GUARD_MEMBERS) != 0 { return Ok(false); }
        if !matches!(self.t_raw(on, abi::OBJECT, name)?, Raw::Absent | Raw::Hole) { return Ok(false); }
        if on.read_table(|t| t.flags & CLOSED != 0) == Some(true) && !self.t_find_member(on, abi::OBJECT, name)?.is_some_and(|m| self.own_member(&m)) {
            return Ok(false);
        }
        if self.t_names_prototype(name) || self.t_inherited_setter(on, name)?.is_some() || self.hook(on, Hook::SetMissing).is_some() {
            return Ok(false);
        }
        Ok(owns(self.rules(), abi::OBJECT, Space::Field, name))
    }

    /// Whether a plain store of `key` on `on` is refused: the table is locked, or closed and `key`
    /// names nothing it holds.
    pub(crate) fn write_refused(&self, on: &Value, key: &Value) -> Res<bool> {
        let Some((kind, locked)) = self.t_shape(on) else { return Ok(false) };
        if locked { return Ok(true); }
        let norm = self.t_normal(kind, key)?;
        self.t_closed_to(on, kind, &norm)
    }

    fn t_closed_to(&self, on: &Value, kind: u32, norm: &Value) -> Res<bool> {
        if !fielded(kind) || kind == abi::CLASS || !self.rules().has(Rules::PROTOTYPE_FIELD) { return Ok(false); }
        if on.read_table(|t| t.flags & CLOSED != 0) != Some(true) { return Ok(false); }
        Ok(!matches!(self.t_raw(on, kind, norm)?, Raw::Plain(_) | Raw::Getset(..)))
    }

    pub fn set_field(&self, on: &Value, name: &Value, value: Value) -> Res<()> {
        self.t_assign(on, name.clone(), value, Space::Field, 0)
    }

    pub(super) fn t_assign(&self, on: &Value, key: Value, value: Value, space: Space, depth: u32) -> Res<()> {
        self.t_assign_with(on, key, value, space, depth, false)
    }

    pub(super) fn t_assign_with(&self, on: &Value, key: Value, value: Value, space: Space, depth: u32, bare: bool) -> Res<()> {
        if depth > MAX_HOPS { return self.raise(abi::STACK_LIMIT); }
        let Some((kind, locked)) = self.t_shape(on) else { return self.t_assign_plain(on, key, value) };
        if locked {
            if self.rules().has(Rules::IGNORED_WRITES) { return Ok(()); }
            if self.rules().has(Rules::FIELD_ROLES) {
                return self.raise_with(abi::TYPE, abi::MSG_STORE, vec![self.kind_name(on), alloc::string::String::new()]);
            }
            return self.detail(abi::TYPE, super::super::library::READONLY);
        }
        if kind == abi::CLASS && super::super::library::strict_calls(self) {
            let shown = self.display_plain(&key, false).unwrap_or_default();
            return self.detail(abi::TYPE, &alloc::format!("attempt to index class with '{shown}'"));
        }
        let rules = self.rules();
        let is_fielded = fielded(kind);
        let norm = self.t_normal(kind, &key)?;
        self.t_valid_key(&norm)?;
        if kind == abi::LIST && space == Space::Field && rules.has(Rules::SPARSE_LISTS) && rules.has(Rules::FIELDS_ARE_KEYS) {
            let name = self.new_text("length")?;
            if self.identical(&name, &norm) { return self.t_resize_list(on, &value); }
        }
        if space == Space::Index {
            if let Some(h) = self.hook(on, Hook::SetIndex) {
                return self.call_value(&h, vec![on.clone(), norm, value]).map(drop);
            }
            if kind == abi::OBJECT {
                if let Some(inner) = self.unboxed(on) { return self.t_assign_with(&inner, key, value, space, depth + 1, bare); }
            }
        }
        if rules.has(Rules::FIELD_ROLES) && is_fielded && space == Space::Field {
            if let Some(done) = self.t_write_roles(on, kind, &norm, &value, bare)? { return Ok(done); }
        }
        if !owns(rules, kind, space, &norm) { return self.raise(abi::TYPE); }
        if self.t_closed_to(on, kind, &norm)? {
            return if rules.has(Rules::IGNORED_WRITES) { Ok(()) } else { self.raise(abi::TYPE) };
        }
        match self.t_raw_at(on, kind, &norm)? {
            (Raw::Getset(_, set), _) => return self.t_call_setter(on, &set, value),
            (Raw::Plain(old), at) => {
                let mut value = kept_kind(rules, kind, &old, value);
                drop(old);
                let plain = !(kind == abi::CLASS && rules.has(Rules::FIELD_ROLES)) && !(rules.has(Rules::NIL_REMOVES) && value.is_nil());
                if let Some(at) = at.filter(|_| plain) {
                    match on.with_table(|t| t.replace_at(at, &norm, value)) {
                        None => return self.raise(abi::TYPE),
                        Some(Ok(old)) => { drop(old); return Ok(()); }
                        Some(Err(v)) => value = v,
                    }
                }
                return self.t_store(on, kind, &norm, value);
            }
            (Raw::Hole | Raw::Absent, _) => {}
        }
        if kind == abi::OBJECT && space == Space::Field && rules.has(Rules::FIELD_ROLES) && self.t_names_prototype(&norm) {
            if value.table_kind() != Some(abi::CLASS) { return self.raise(abi::TYPE); }
            return self.t_set_prototype(on, value);
        }
        if is_fielded {
            if let Some(set) = self.t_inherited_setter(on, &norm)? { return self.t_call_setter(on, &set, value); }
            if kind == abi::CLASS && rules.has(Rules::SHARED_CLASS_FIELDS) {
                let ancestors = on.read_table(|t| t.linear.clone()).unwrap_or_default();
                for ancestor in ancestors {
                    if let Raw::Plain(held) = self.t_raw(&ancestor, abi::CLASS, &norm)? {
                        if self.is_callable(&held) { break; }
                        return self.t_store(&ancestor, abi::CLASS, &norm, value);
                    }
                }
            }
        }
        if let Some(h) = self.hook(on, Hook::SetMissing) {
            if h.table_kind().is_some() && !self.is_callable(&h) {
                return self.t_assign(&h, norm, value, Space::Index, depth + 1);
            }
            return self.call_value(&h, vec![on.clone(), norm, value]).map(drop);
        }
        if key.tag() == abi::BOOL && norm.tag() == abi::INT && !is_fielded {
            return self.t_store(on, kind, &key, value);
        }
        self.t_store(on, kind, &norm, value)
    }

    /// Assigning the length of a list: the tail goes, or holes extend it.
    fn t_resize_list(&self, on: &Value, value: &Value) -> Res<()> {
        let n = self.to_int(value)?;
        let Ok(n) = usize::try_from(n) else { return self.raise(abi::BOUNDS) };
        if n > u32::MAX as usize { return self.raise(abi::BOUNDS); }
        let grown = on.with_table(|t| {
            if n <= t.items.len() { t.items.truncate(n); return true; }
            if t.items.try_reserve(n - t.items.len()).is_err() { return false; }
            t.items.resize(n, Value::HOLE);
            true
        });
        if grown == Some(true) { Ok(()) } else { self.exhausted() }
    }

    /// Whether `key` is the field whose assignment replaces the prototype.
    fn t_names_prototype(&self, key: &Value) -> bool {
        let Some(&(_, constant)) = self.state().module.kind_names.iter().find(|(k, _)| *k == abi::NAME_PROTOTYPE) else { return false };
        self.identical(self.constant(constant), key)
    }

    /// A field write the roles of the holder take over, or None when the default procedure applies.
    fn t_write_roles(&self, on: &Value, kind: u32, key: &Value, value: &Value, bare: bool) -> Res<Option<()>> {
        let guard = self.t_guard(on, kind);
        if guard & GUARD_WRITE != 0 && !bare {
            let holder = self.t_holder(on, kind);
            if let Some(write) = self.t_role(&holder, Hook::FieldWrite) {
                self.call_value(&write, vec![on.clone(), key.clone(), value.clone()])?;
                return Ok(Some(()));
            }
        }
        if guard & GUARD_MEMBERS != 0 {
            if let Some((member, write)) = self.t_member_role(on, kind, key, Hook::MemberWrite)? {
                if self.own_member(&member) { return Ok(None); }
                self.call_value(&write, vec![member, on.clone(), value.clone()])?;
                return Ok(Some(()));
            }
        }
        if kind != abi::CLASS && on.read_table(|t| t.flags & CLOSED != 0) == Some(true) {
            let own = |l: &Self| -> Res<bool> { Ok(l.t_find_member(on, kind, key)?.is_some_and(|m| l.own_member(&m))) };
            if !matches!(self.t_raw(on, kind, key)?, Raw::Plain(_) | Raw::Getset(..)) && !own(self)? {
                let shown = self.display_plain(key, false).unwrap_or_default();
                let text = alloc::format!("'{}' object has no attribute '{}' and no __dict__ for setting new attributes", self.t_class_label(on), shown);
                return self.detail(abi::MISSING_FIELD, &text);
            }
        }
        Ok(None)
    }

    fn t_assign_plain(&self, on: &Value, key: Value, value: Value) -> Res<()> {
        #[cfg(feature = "aot-buffer")]
        if let Some(m) = self.memory_info(on) {
            return match int_key(self.rules(), &key) {
                Some(i) => self.memory_set_index(&m, i, &value),
                None => self.raise(abi::TYPE),
            };
        }
        #[cfg(feature = "aot-buffer")]
        if let Some(info) = self.typed_info(on) {
            let Some(i) = int_key(self.rules(), &key) else {
                let shown = self.display_plain(&key, false).unwrap_or_default();
                return self.raise_with(abi::TYPE, abi::MSG_STORE, vec![self.kind_name(on), shown]);
            };
            return match at(self.rules().index(), i, self.typed_count(&info)) {
                Some(pos) => self.typed_write(&info, pos, &value),
                None if info.lenient() => Ok(()),
                None => self.raise(abi::BOUNDS),
            };
        }
        #[cfg(feature = "aot-buffer")]
        if let Some(done) = self.bytes_assign(on, &key, &value) { return done; }
        #[cfg(feature = "aot-regex")]
        if let Some(done) = self.regex_assign(on, &key, &value) { return done; }
        let Some(fields) = on.with_function(|f| f.fields.clone()) else { return {
            if on.tag() > abi::HOLE && self.rules().has(Rules::IGNORED_WRITES) { return Ok(()); }
            let shown = self.display_plain(&key, false).unwrap_or_default();
            self.raise_with(abi::TYPE, abi::MSG_STORE, vec![self.kind_name(on), shown])
        } };
        let fields = if fields.is_nil() {
            let created = self.new_table(Table::new(abi::OBJECT))?;
            let keep = created.clone();
            on.with_function(|f| f.fields = keep);
            created
        } else {
            fields
        };
        self.set_field(&fields, &key, value)
    }

    /// Remove an own key. The result is the value it held.
    pub fn remove(&self, on: &Value, key: &Value) -> Res<Option<Value>> {
        let Some((kind, locked)) = self.t_shape(on) else { return self.raise(abi::TYPE) };
        if locked || on.read_table(|t| t.flags & SEALED != 0) == Some(true) { return self.raise(abi::TYPE); }
        let rules = self.rules();
        if fielded(kind) && !rules.has(Rules::FIELDS_ARE_KEYS) {
            return match self.hook(on, Hook::DeleteIndex) {
                Some(h) => self.call_value(&h, vec![on.clone(), key.clone()]).map(|_| Some(Value::NIL)),
                None => match self.unboxed(on) {
                    Some(inner) => self.remove(&inner, key),
                    None => self.raise_with(abi::TYPE, abi::MSG_DELETE, alloc::vec![self.kind_name(on)]),
                },
            };
        }
        let norm = self.t_normal(kind, key)?;
        let lay = layout(kind, rules);
        if lay != Layout::Hashed {
            if let Some(i) = int_key(rules, &norm) {
                let (policy, sparse) = (rules.index(), rules.has(Rules::SPARSE_LISTS));
                let taken = on.with_table(|t| t.item_take(lay == Layout::Array, policy, i, sparse)).flatten();
                match taken {
                    Some(v) if v.tag() == abi::HOLE => return Ok(None),
                    Some(v) => return Ok(Some(v)),
                    None if lay == Layout::Positional => return Ok(None),
                    None => {}
                }
            }
        }
        let Some(me) = on.handle() else { return self.raise(abi::TYPE) };
        let (hash, stored) = self.t_hashing(on, &norm)?;
        let norm = stored.unwrap_or(norm);
        let entry = on.with_table(|t| t.take(hash, |k| self.t_same(me, k, &norm))).flatten();
        Ok(entry.map(|e| match e.val {
            Prop::Plain(v) => v,
            Prop::Getset(_) => Value::NIL,
        }))
    }

    /// Remove an own field by the default procedure: the entry goes, accessors included.
    pub(in crate::managed::dynamic) fn t_remove_own(&self, on: &Value, key: &Value) -> Res<bool> {
        let Some((kind, locked)) = self.t_shape(on) else { return self.raise(abi::TYPE) };
        if locked || on.read_table(|t| t.flags & SEALED != 0) == Some(true) { return self.raise(abi::TYPE); }
        let norm = self.t_normal(kind, key)?;
        let Some(me) = on.handle() else { return self.raise(abi::TYPE) };
        let hash = self.hash(&norm)?;
        let entry = on.with_table(|t| t.take(hash, |k| self.t_same(me, k, &norm))).flatten();
        if kind == abi::CLASS { self.t_changed(); }
        Ok(entry.is_some())
    }

    /// Assign a field by the default procedure of the roles.
    pub(in crate::managed::dynamic) fn field_assign_bare(&self, on: &Value, name: Value, value: Value) -> Res<()> {
        self.t_assign_with(on, name, value, Space::Field, 0, true)
    }

    /// Delete a field through the roles of the holder. False when there was nothing to delete.
    pub(in crate::managed::dynamic) fn field_erase(&self, on: &Value, key: &Value, bare: bool) -> Res<bool> {
        let Some((kind, _)) = self.t_shape(on) else { return self.raise(abi::TYPE) };
        if !fielded(kind) { return self.raise(abi::TYPE); }
        let guard = self.t_guard(on, kind);
        if guard & GUARD_ERASE != 0 && !bare {
            let holder = self.t_holder(on, kind);
            if let Some(erase) = self.t_role(&holder, Hook::FieldErase) {
                self.call_value(&erase, vec![on.clone(), key.clone()])?;
                return Ok(true);
            }
        }
        if guard & GUARD_MEMBERS != 0 {
            if let Some((member, erase)) = self.t_member_role(on, kind, key, Hook::MemberErase)? {
                self.call_value(&erase, vec![member, on.clone()])?;
                return Ok(true);
            }
        }
        self.t_remove_own(on, key)
    }

    /// The Delete service: whether the key existed.
    pub(super) fn t_delete(&self, on: &Value, key: &Value) -> Res<bool> {
        if self.rules().has(Rules::PROTOTYPE_FIELD) {
            if let Some(h) = self.hook(on, Hook::DeleteIndex) {
                let done = self.call_value(&h, vec![on.clone(), key.clone()])?;
                return self.truthy(&done);
            }
        }
        let existed = self.remove(on, key)?.is_some();
        if !existed && self.rules().has(Rules::MISSING_THROWS) {
            let positional = self.t_shape(on).is_some_and(|(k, _)| layout(k, self.rules()) == Layout::Positional);
            return if positional { self.raise_with(abi::BOUNDS, abi::MSG_DELETE_POSITION, alloc::vec![self.kind_name(on)]) } else { self.missing_key(key) };
        }
        Ok(existed)
    }

    pub fn contains(&self, on: &Value, key: &Value) -> Res<bool> {
        let rules = self.rules();
        #[cfg(feature = "aot-buffer")]
        if let Some(info) = self.typed_info(on) {
            for item in self.typed_values(&info)? {
                if self.equal(&item, key)? { return Ok(true); }
            }
            return Ok(false);
        }
        #[cfg(feature = "aot-buffer")]
        if let Some(found) = self.frozen_contains(on, key) { return found; }
        let Some((kind, _)) = self.t_shape(on) else {
            if on.is_text() {
                let found = self.intrinsic(Intrinsic::TextContains, vec![on.clone(), key.clone()])?;
                return self.truthy(&found);
            }
            return if on.tag() <= abi::HOLE && rules.has(Rules::NIL_IS_EMPTY) { Ok(false) } else { self.raise(abi::NOT_ITERABLE) };
        };
        if let Some(h) = self.hook(on, Hook::Contains) {
            let found = self.call_value(&h, vec![on.clone(), key.clone()])?;
            return self.truthy(&found);
        }
        if let Some(inner) = self.unboxed(on) { return self.contains(&inner, key); }
        match kind {
            abi::MAP | abi::SET => {
                let norm = self.t_normal(kind, key)?;
                Ok(!matches!(self.t_raw(on, kind, &norm)?, Raw::Absent | Raw::Hole))
            }
            abi::OBJECT | abi::CLASS if rules.has(Rules::FIELDS_ARE_KEYS) => {
                let norm = self.t_normal(kind, key)?;
                if !matches!(self.t_raw(on, kind, &norm)?, Raw::Absent | Raw::Hole) { return Ok(true); }
                self.t_has_inherited(on, &norm)
            }
            _ => {
                let mut i = 0;
                while let Some(item) = on.with_table(|t| t.items.get(i).cloned()).flatten() {
                    if item.tag() != abi::HOLE && self.equal(&item, key)? { return Ok(true); }
                    i += 1;
                }
                if matches!(kind, abi::LIST | abi::TUPLE | abi::VALUE) { return Ok(false); }
                for item in self.collect(on)? {
                    if self.equal(&item, key)? { return Ok(true); }
                }
                Ok(false)
            }
        }
    }

    pub fn length(&self, v: &Value) -> Res<usize> {
        if v.is_text() { return Ok(self.text_units(v)); }
        #[cfg(feature = "aot-buffer")]
        if let Some(n) = self.memory_length(v) { return n; }
        #[cfg(feature = "aot-buffer")]
        if let Some(n) = self.typed_len(v) { return Ok(n); }
        #[cfg(feature = "aot-buffer")]
        if let Some(n) = self.frozen_len(v) { return Ok(n); }
        let rules = self.rules();
        let Some((kind, items, entries, has_proto)) =
            v.read_table(|t| (t.kind, t.items.len(), t.entries(), !t.proto.is_nil()))
        else {
            return if v.tag() <= abi::HOLE && rules.has(Rules::NIL_IS_EMPTY) { Ok(0) } else { self.raise_with(abi::TYPE, abi::MSG_LENGTH, vec![self.kind_name(v)]) };
        };
        if has_proto {
            if let Some(h) = self.hook(v, Hook::Len) {
                let n = self.call_value(&h, vec![v.clone()])?;
                return usize::try_from(self.to_int(&n)?).or_else(|_| self.raise(abi::TYPE));
            }
            if let Some(inner) = self.unboxed(v) { return self.length(&inner); }
        }
        match kind {
            abi::LIST | abi::TUPLE => Ok(items),
            abi::MAP if table::counts_array(kind, rules) => Ok(items),
            abi::MAP | abi::SET | abi::VALUE => Ok(entries),
            _ => self.raise(abi::TYPE),
        }
    }
}

/// What tells receivers apart in a method site's cache: the shape and the prototype of a table
/// whose shape names its fields, or zero and the receiver itself for a class.
fn site_key(t: &Table, on: &Value) -> Option<(u64, Option<Handle>)> {
    if t.shaped_alone() { return Some((t.direct.shape, t.proto.handle())); }
    (t.kind == abi::CLASS).then(|| (0, on.handle()))
}

/// Mark `t` so that its changes count in [`table::changes`]. Marking is no change.
/// The slots a table that starts growing its fields gets room for, so the next few need no new room.
const FIRST_ROOM: usize = 4;

fn watch_table(t: &Value) {
    if t.read_table(|t| t.flags & table::WATCHED == 0) == Some(true) {
        t.adjust_table(|t| t.flags |= table::WATCHED);
    }
}
