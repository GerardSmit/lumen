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

fn number_key(rules: Rules, key: &Value) -> Value {
    let Some(n) = key.as_num() else { return key.clone() };
    if rules.has(Rules::NUMERIC_KEYS_UNIFY) {
        if let Some(i) = Value::num(n).as_index() { return Value::int(i); }
    }
    if key.tag() != abi::NUM { return key.clone(); }
    if n.is_nan() { Value::num(f64::NAN) } else if n == 0.0 { Value::num(0.0) } else { key.clone() }
}

impl Context {
    /// Kind of a table and whether it rejects writes.
    pub(super) fn t_shape(&self, on: &Value) -> Option<(u32, bool)> {
        on.with_table(|t| (t.kind, t.frozen() || t.kind == abi::TUPLE))
    }

    /// The key as the table stores it: text for object fields, unified numbers.
    pub(super) fn t_normal(&self, kind: u32, key: &Value) -> Res<Value> {
        let rules = self.rules();
        let as_text = rules.has(Rules::TEXT_KEYS) && fielded(kind);
        match key.tag() {
            abi::REF => if as_text && !key.is_text() { self.t_text_key(key) } else { Ok(key.clone()) },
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
        let (Some(a), Some(b)) = (stored.handle(), probe.handle()) else { return false };
        if a == me || b == me { return false; }
        self.identical(stored, probe)
    }

    pub(super) fn t_raw(&self, on: &Value, kind: u32, key: &Value) -> Res<Raw> {
        let rules = self.rules();
        let lay = layout(kind, rules);
        if lay != Layout::Hashed {
            if let Some(i) = int_key(rules, key) {
                let found = on.with_table(|t| item_at(lay, rules, t, i).and_then(|p| t.items.get(p).cloned())).flatten();
                match found {
                    Some(v) if v.tag() == abi::HOLE => return Ok(Raw::Hole),
                    Some(v) => return Ok(Raw::Plain(v)),
                    None if lay == Layout::Positional => return Ok(Raw::Absent),
                    None => {}
                }
            }
        }
        let Some(me) = on.handle() else { return Ok(Raw::Absent) };
        let hint = self.name_hint(key).map(|(_, hint)| &hint.field);
        match on.with_table(|t| match hint {
            _ if t.map.is_empty() => Some(None),
            Some(at) => t.plain_at(at.get() as usize, key).map(Some),
            None => None,
        }) {
            None | Some(Some(None)) => return Ok(Raw::Absent),
            Some(Some(Some(v))) => return Ok(Raw::Plain(v)),
            Some(None) => {}
        }
        let (hash, stored) = self.t_hashing(on, key)?;
        let key = stored.as_ref().unwrap_or(key);
        let prop = on.with_table(|t| {
            let at = t.find(hash, |k| self.t_same(me, k, key))?;
            if let Some(hint) = hint { hint.set(at as u32); }
            t.prop(at).cloned()
        }).flatten();
        Ok(match prop {
            None => Raw::Absent,
            Some(Prop::Plain(v)) => Raw::Plain(v),
            Some(Prop::Getset(g)) => { let g = *g; Raw::Getset(g.get, g.set) }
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
            || (fields_are_keys && rules.has(Rules::PROTOTYPE_FIELD) && on.with_table(|t| !t.proto.is_nil()) == Some(true));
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
        if want.space == Space::Index && rules.has(Rules::FIELD_ROLES) && !matches!(on.tag(), abi::REF | abi::NATIVE) {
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
        on.with_table(|t| {
            if !matches!(t.kind, abi::LIST | abi::TUPLE | abi::MAP) || !self.t_unhooked(t, Hook::GetIndex) { return None; }
            let rules = self.rules();
            let at = item_at(layout(t.kind, rules), rules, t, index)?;
            t.items.get(at).filter(|v| v.tag() != abi::HOLE).cloned()
        })?
    }

    /// Whether a number indexes only the hashed part of this map, unseen by prototypes and hooks.
    fn t_hashes(&self, t: &Table, key: &Value) -> bool {
        matches!(key.tag(), abi::INT | abi::INT32 | abi::NUM) && t.kind == abi::MAP && t.items.is_empty() && t.keys.is_nil()
            && t.proto.is_nil() && t.linear.is_empty() && !self.rules().has(Rules::PROTOTYPE_FIELD)
    }

    /// The value under a number in a map, when the general lookup would find just that.
    pub(super) fn t_entry(&self, on: &Value, key: &Value) -> Option<Value> {
        if on.with_table(|t| self.t_hashes(t, key)) != Some(true) { return None; }
        let key = number_key(self.rules(), key);
        let hash = self.hash(&key).ok()?;
        on.with_table(|t| match t.find(hash, |k| k.same(&key)) {
            Some(at) => match t.prop(at)? {
                Prop::Plain(v) if v.tag() != abi::HOLE => Some(v.clone()),
                _ => None,
            },
            None => (!self.rules().has(Rules::MISSING_THROWS)).then_some(Value::NIL),
        })?
    }

    /// Store a value under a number in a map. False when the general store must decide.
    pub(super) fn t_set_entry(&self, on: &Value, key: &Value, value: &Value) -> bool {
        let rules = self.rules();
        if value.is_nil() || on.with_table(|t| !t.frozen() && self.t_hashes(t, key)) != Some(true) { return false; }
        let key = number_key(rules, key);
        // The first element of an array part, and a key that is not a number.
        if key.as_num().is_none_or(f64::is_nan) || layout(abi::MAP, rules) == Layout::Array && key.as_index() == Some(1) { return false; }
        let Ok(hash) = self.hash(&key) else { return false };
        let old = on.with_table(|t| {
            if t.find(hash, |k| k.same(&key)).and_then(|at| t.prop(at)).is_some_and(|p| !matches!(p, Prop::Plain(_))) { return Old::Full; }
            t.put(hash, &key, Prop::Plain(value.clone()), |k| k.same(&key))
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
            if !matches!(t.kind, abi::LIST | abi::MAP) || t.frozen() || !self.t_unhooked(t, Hook::SetIndex) { return None; }
            let rules = self.rules();
            let lay = layout(t.kind, rules);
            if let Some(at) = item_at(lay, rules, t, index) {
                let slot = t.items.get_mut(at).filter(|v| v.tag() != abi::HOLE)?;
                return Some(core::mem::replace(slot, value.clone()));
            }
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

    /// The global named by a constant, read at the position it was last found at. The key
    /// there is compared by identity, so a moved or removed entry misses.
    pub(super) fn global_at_hint(&self, constant: u32) -> Option<Value> {
        let state = self.state();
        let position = state.module.hints.get(constant as usize)?.global.get();
        let name = self.constant(constant);
        state.globals.with_table(|t| t.plain_at(position as usize, name))?
            .filter(|v| v.tag() != abi::HOLE)
    }

    /// Remember where a constant's global is.
    pub(super) fn hint_global(&self, constant: u32) {
        let state = self.state();
        if state.module.hints.get(constant as usize).is_none_or(|h| h.global.get() != u32::MAX) { return; }
        let name = self.constant(constant);
        let (Some(me), Ok((hash, None))) = (state.globals.handle(), self.t_hashing(&state.globals, name)) else { return };
        let found = state.globals.with_table(|t| t.find(hash, |k| self.t_same(me, k, name))).flatten();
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
        if is_fielded && kind != abi::CLASS && rules.has(Rules::PROTOTYPE_FIELD) && on.with_table(|t| t.flags & CLOSED != 0) == Some(true) {
            if !matches!(self.t_raw(on, kind, &norm)?, Raw::Plain(_) | Raw::Getset(..)) {
                return if rules.has(Rules::IGNORED_WRITES) { Ok(()) } else { self.raise(abi::TYPE) };
            }
        }
        match self.t_raw(on, kind, &norm)? {
            Raw::Getset(_, set) => return self.t_call_setter(on, &set, value),
            Raw::Plain(_) => return self.t_store(on, kind, &norm, value),
            Raw::Hole | Raw::Absent => {}
        }
        if kind == abi::OBJECT && space == Space::Field && rules.has(Rules::FIELD_ROLES) && self.t_names_prototype(&norm) {
            if value.table_kind() != Some(abi::CLASS) { return self.raise(abi::TYPE); }
            return self.t_set_prototype(on, value);
        }
        if is_fielded {
            if let Some(set) = self.t_inherited_setter(on, &norm)? { return self.t_call_setter(on, &set, value); }
            if kind == abi::CLASS && rules.has(Rules::SHARED_CLASS_FIELDS) {
                let ancestors = on.with_table(|t| t.linear.clone()).unwrap_or_default();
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
                self.call_value(&write, vec![member, on.clone(), value.clone()])?;
                return Ok(Some(()));
            }
        }
        if kind != abi::CLASS && on.with_table(|t| t.flags & CLOSED != 0) == Some(true) {
            if !matches!(self.t_raw(on, kind, key)?, Raw::Plain(_) | Raw::Getset(..)) {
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
        if locked || on.with_table(|t| t.flags & SEALED != 0) == Some(true) { return self.raise(abi::TYPE); }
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
        if locked || on.with_table(|t| t.flags & SEALED != 0) == Some(true) { return self.raise(abi::TYPE); }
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
            v.with_table(|t| (t.kind, t.items.len(), t.entries(), !t.proto.is_nil()))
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
            abi::MAP if layout(kind, rules) == Layout::Array => Ok(items),
            abi::MAP | abi::SET | abi::VALUE => Ok(entries),
            _ => self.raise(abi::TYPE),
        }
    }
}
