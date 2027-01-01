//! Reading and writing keys and fields under the language rules.
use alloc::vec;
use super::proto::{own_nothing, GUARD_ERASE, GUARD_MEMBERS, GUARD_READ, GUARD_WRITE};
use super::described::Described;
use super::*;

#[cfg(feature = "aot-buffer")]
use super::super::typed::Info as ViewInfo;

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
    /// Only test the presence of a descriptor. Never read an accessor.
    pub presence: bool,
}

impl Want {
    pub(super) const FIELD: Self = Self { space: Space::Field, call: false, bare: false, presence: false };
    const PRESENT: Self = Self { presence: true, ..Self::FIELD };
}

pub(super) enum Raw {
    Absent,
    Hole,
    Plain(Value),
    Locked(bool, Value),
    /// The text and its implied key. Presence and refusal need no substring.
    Text(Value, TextProperty),
    /// Getter, setter and whether the property can be reconfigured.
    Getset(Value, Value, bool),
}

#[derive(Clone, Copy)]
pub(in crate::managed::dynamic) enum TextProperty {
    Length,
    Unit(usize),
}

impl TextProperty {
    fn enumerable(self) -> bool { matches!(self, Self::Unit(_)) }

    pub(super) fn read(self, ctx: &Context, text: &Value) -> Res<Value> {
        match self {
            Self::Length => Ok(super::super::library::int_out(ctx, ctx.text_units(text) as i64)),
            Self::Unit(i) => ctx.text_at(text, i),
        }
    }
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

/// Only lists (and texts) whose fields are zero-based text keys share positions with index spellings.
/// Numeric and text entries of a map remain distinct.
pub(super) fn text_positions(kind: u32, rules: Rules) -> bool {
    kind == abi::LIST && rules.has(Rules::TEXT_KEYS) && rules.has(Rules::FIELDS_ARE_KEYS)
        && rules.index() == crate::aot_abi::ZERO_BASED && !rules.has(Rules::TRUNCATED_POSITIONS)
}

/// An invalid numeric name stays numeric, so it cannot reach a prototype
/// and a write still performs the element conversion.
#[cfg(feature = "aot-buffer")]
enum ViewKey {
    Number(Option<usize>),
    Name(Value),
}

#[cfg(feature = "aot-buffer")]
impl ViewKey {
    fn number(n: f64) -> Self {
        Self::Number(Value::num(n).as_index().and_then(|i| usize::try_from(i).ok()))
    }

    fn from_bytes(bytes: &[u8], rules: Rules) -> Option<Self> {
        use super::super::number::{format_number, parse_number_with};
        if let Some(i) = cursor::index_of(bytes) { return Some(Self::Number(usize::try_from(i).ok())); }
        // Numeric -0 names element zero. The *string* "-0" is a special
        // canonical name and never names a valid element.
        if matches!(bytes, b"-0" | b"NaN" | b"Infinity" | b"-Infinity") { return Some(Self::Number(None)); }
        if !matches!(bytes.first(), Some(b'0'..=b'9' | b'-')) { return None; }
        let text = core::str::from_utf8(bytes).ok()?;
        let n = parse_number_with(text, rules.format())?;
        (format_number(n, rules.format()) == text).then(|| Self::number(n))
    }
}

fn item_at(lay: Layout, rules: Rules, len: usize, index: i64) -> Option<usize> {
    match lay {
        Layout::Positional => at(rules.index(), index, len),
        Layout::Array => array_slot(index, len),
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

pub(super) fn number_key(rules: Rules, key: &Value) -> Value {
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

impl Value {
    /// None for an ordinary table, NIL for a collection with no properties yet.
    pub(in crate::managed::dynamic) fn collection_fields(&self) -> Option<Value> {
        self.read_table(|t| t.separate.then(|| t.properties.clone())).flatten()
    }
}

impl Context {
    pub(super) fn t_collection_fields(&self, on: &Value) -> Res<Option<Value>> {
        let Some(fields) = on.collection_fields() else { return Ok(None) };
        if !fields.is_nil() { return Ok(Some(fields)); }
        let fields = self.new_table(Table::new(abi::OBJECT))?;
        on.with_table(|t| t.properties = fields.clone());
        Ok(Some(fields))
    }

    /// Kind of a table and whether it rejects writes.
    pub(super) fn t_shape(&self, on: &Value) -> Option<(u32, bool)> {
        on.kind_and_lock().map(|(kind, frozen)| (kind, frozen || kind == abi::TUPLE))
    }

    /// The key as the table stores it: text for object fields, unified numbers.
    pub(in crate::managed::dynamic) fn t_normal(&self, kind: u32, key: &Value) -> Res<Value> {
        let rules = self.rules();
        if text_positions(kind, rules) {
            if let Some(n) = key.as_num() {
                // Both signs of zero denote position zero. Other numbers outside the
                // array-index domain name ordinary properties, including 2^32 - 1.
                return match Value::num(n).as_index() {
                    Some(i) if (0..i64::from(u32::MAX)).contains(&i) => Ok(Value::int(i)),
                    _ => self.t_text_key(key),
                };
            }
            if !key.is_text() { return self.t_text_key(key); }
        }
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
        if let Some(made) = self.primitive(key, "string")? {
            return if made.is_text() { Ok(made) } else { self.t_text_key(&made) };
        }
        let text = self.display(key, false)?;
        self.new_text(&text)
    }

    /// Recognize a canonical index only when seeking an element. Hooks and
    /// prototype lookup still see the original text, and symbols keep their identity.
    fn t_item_key(&self, on: &Value, kind: u32, rules: Rules, key: &Value) -> Res<Option<i64>> {
        if !text_positions(kind, rules) || !key.is_text() { return Ok(int_key(rules, key)); }
        let Some(index) = self.t_position_spelling(key)? else { return Ok(None) };
        // An explicitly defined property is stored with the named properties.
        if on.read_table(|t| !t.bare()) == Some(true) && self.t_own_prop(on, key, self.hash(key)?).is_some() {
            return Ok(None);
        }
        Ok(Some(i64::from(index)))
    }

    pub(super) fn t_position_spelling(&self, key: &Value) -> Res<Option<u32>> {
        self.t_short_name(key, cursor::index_of)
    }

    /// An index spelling has at most ten bytes. Inspect short names in place.
    fn t_short_name<T>(&self, key: &Value, read: impl FnOnce(&[u8]) -> Option<T>) -> Res<Option<T>> {
        if !key.is_text() { return Ok(None); }
        if let Some(short) = Short::of(key.word()) { return Ok(read(short.bytes())); }
        let Some(text) = self.text_raw(key) else { return Ok(None) };
        if text.symbol || text.buffer.len() > 10 { return Ok(None); }
        self.try_storage(|| text.buffer.try_flatten().then_some(()))?;
        Ok(read(text.bytes()))
    }

    /// Only canonical position names denote units. A symbol with the same spelling
    /// and a numeric-looking name such as "01" are ordinary keys.
    pub(in crate::managed::dynamic) fn t_text_property(&self, text: &Value, name: &Value) -> Res<Option<TextProperty>> {
        self.t_short_name(name, |bytes| {
            if bytes == b"length" { return Some(TextProperty::Length); }
            let i = cursor::index_of(bytes)? as usize;
            (i < self.text_units(text)).then_some(TextProperty::Unit(i))
        })
    }

    /// Integer keys stay unboxed for ordinary dense positions. A named
    /// descriptor leaves a hole, and spelling the index finds that entry.
    pub(super) fn t_position_name(&self, on: &Value, kind: u32, key: &Value) -> Res<Option<Value>> {
        if key.tag() != abi::INT || !text_positions(kind, self.rules()) { return Ok(None); }
        let Some(index) = key.as_index().filter(|i| (0..i64::from(u32::MAX)).contains(i)) else { return Ok(None) };
        let named = on.read_table(|t| !t.map.is_empty()
            && t.items.get(index as usize).is_some_and(|v| v.tag() == abi::HOLE));
        if named == Some(true) { self.t_text_key(key).map(Some) } else { Ok(None) }
    }

    /// An accessor or a hidden list index needs the descriptor table.
    /// Reserve before publishing either half of the change, then suppress
    /// all direct element reads and writes by leaving the position a hole.
    pub(super) fn t_put_descriptor(&self, on: &Value, kind: u32, key: &Value, prop: Prop) -> Res<()> {
        let spelling = if text_positions(kind, self.rules()) && key.tag() == abi::INT {
            Some(self.t_text_key(key)?)
        } else { None };
        let key = spelling.as_ref().unwrap_or(key);
        let position = if text_positions(kind, self.rules()) {
            self.t_position_spelling(key)?.map(|i| i as usize)
        } else { None };
        let hash = self.hash(key)?;
        let Some(me) = on.handle() else { return self.raise(abi::TYPE) };
        match on.with_table(|t| {
            if position.is_some_and(|p| !t.reserve_item(p)) { return Old::Full; }
            let old = t.put(hash, key, prop, |k| self.t_same(me, k, key));
            if let Some(pos) = position.filter(|_| !matches!(old, Old::Full)) {
                if pos >= t.items.len() { t.items.resize(pos + 1, Value::HOLE); }
                else { t.items[pos] = Value::HOLE; }
            }
            old
        }) {
            None => self.raise(abi::TYPE),
            Some(Old::Full) => self.exhausted(),
            Some(_) => Ok(()),
        }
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
    pub(super) fn t_raw_at(&self, on: &Value, kind: u32, key: &Value) -> Res<(Raw, Option<usize>)> {
        let rules = self.rules();
        let lay = layout(kind, rules);
        let spelling = self.t_position_name(on, kind, key)?;
        let key = spelling.as_ref().unwrap_or(key);
        if lay != Layout::Hashed {
            if let Some(i) = self.t_item_key(on, kind, rules, key)? {
                let found = on.read_table(|t| item_at(lay, rules, t.items.len(), i).and_then(|p| t.items.get(p).cloned())).flatten();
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
        enum Probe { Empty, Hit(Value), Text(Value), Search }
        match on.read_table(|t| {
            if let Some(text) = t.text_elements() { return Probe::Text(text.clone()); }
            if t.bare() { return Probe::Empty; }
            hint.and_then(|at| t.plain_at(at.get() as usize, key)).map_or(Probe::Search, Probe::Hit)
        }) {
            None | Some(Probe::Empty) => return Ok((Raw::Absent, None)),
            Some(Probe::Hit(v)) => return Ok((Raw::Plain(v), hint.map(|at| at.get() as usize))),
            Some(Probe::Search) => {}
            Some(Probe::Text(text)) => {
                if let Some(property) = self.t_text_property(&text, key)? {
                    return Ok((Raw::Text(text, property), None));
                }
            }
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
            Some((_, _, Prop::Locked(c, v))) => (Raw::Locked(c, v), None),
            Some((_, _, Prop::Getset(g))) => { let g = *g; (Raw::Getset(g.get, g.set, g.configurable), None) }
        })
    }

    pub(super) fn t_call_getter(&self, on: &Value, getter: &Value) -> Res<Value> {
        if getter.is_nil() { return if self.rules().has(Rules::MISSING_THROWS) { self.raise(abi::MISSING_FIELD) } else { Ok(Value::NIL) }; }
        self.call_value(getter, vec![on.clone()])
    }

    pub(super) fn t_call_setter(&self, on: &Value, setter: &Value, value: Value) -> Res<()> {
        if setter.is_nil() { return if self.rules().has(Rules::IGNORED_WRITES) { Ok(()) } else { self.raise(abi::TYPE) }; }
        self.call_value(setter, vec![on.clone(), value]).map(drop)
    }

    pub(super) fn t_find(&self, on: &Value, key: &Value, want: Want, depth: u32) -> Res<Option<Value>> {
        if depth > MAX_HOPS { return self.raise(abi::STACK_LIMIT); }
        let Some((kind, _)) = self.t_shape(on) else { return self.t_find_plain(on, key, want) };
        let rules = self.rules();
        let is_fielded = fielded(kind);
        let fields_are_keys = rules.has(Rules::FIELDS_ARE_KEYS);
        let fields = if matches!(kind, abi::MAP | abi::SET) { on.collection_fields() } else { None };
        let norm = self.t_normal(if fields.is_some() { abi::OBJECT } else { kind }, key)?;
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
            let raw = match fields {
                Some(f) if f.is_nil() => Raw::Absent,
                Some(f) => self.t_raw(&f, abi::OBJECT, &norm)?,
                None => self.t_raw(on, kind, &norm)?,
            };
            match raw {
                Raw::Plain(_) | Raw::Locked(..) | Raw::Getset(..) | Raw::Text(..) if want.presence => return Ok(Some(Value::NIL)),
                Raw::Text(text, property) => return property.read(self, &text).map(Some),
                Raw::Plain(v) | Raw::Locked(_, v) if class_like => return self.t_member(on, kind, v, want).map(Some),
                Raw::Plain(v) | Raw::Locked(_, v) => return Ok(Some(v)),
                Raw::Getset(get, _, _) => return self.t_call_getter(on, &get).map(Some),
                Raw::Hole | Raw::Absent => {}
            }
        }
        let inherits = is_fielded
            || (fields_are_keys && rules.has(Rules::PROTOTYPE_FIELD) && on.read_table(|t| !t.proto.is_nil()) == Some(true));
        if inherits {
            let name = (text_positions(kind, rules) && norm.as_index().is_some()).then(|| self.t_text_key(&norm)).transpose()?;
            if let Some(v) = self.t_inherited(on, kind, name.as_ref().unwrap_or(&norm), want)? { return Ok(Some(v)); }
        }
        if class_like {
            if let Some(v) = self.t_from_meta(on, &norm)? { return Ok(Some(v)); }
        }
        if (want.space == Space::Field || fields_are_keys) && norm.is_text() {
            if let Some(v) = self.t_builtin(on, &norm, want)? { return Ok(Some(v)); }
        }
        if !want.bare && !want.presence {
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
        self.t_find(on, name, Want { bare: true, ..Want::FIELD }, 0)
    }

    /// The result of a hook: a function is called with the receiver and key,
    /// a table is indexed.
    fn t_through(&self, on: &Value, hook: &Value, key: &Value, depth: u32) -> Res<Value> {
        if hook.table_kind().is_some() && !self.is_callable(hook) {
            let want = Want { space: Space::Index, ..Want::FIELD };
            return Ok(self.t_find(hook, key, want, depth + 1)?.unwrap_or(Value::NIL));
        }
        self.call_value(hook, vec![on.clone(), key.clone()])
    }

    fn not_indexable<T>(&self, on: &Value, key: &Value) -> Res<T> {
        let shown = self.display_plain(key, false).unwrap_or_default();
        self.raise_with(abi::TYPE, abi::MSG_INDEX, vec![self.kind_name(on), shown])
    }

    #[cfg(feature = "aot-buffer")]
    fn t_view_key(&self, on: &Value, info: &mut ViewInfo, key: &Value) -> Res<ViewKey> {
        if let Some(n) = key.as_num() { return Ok(ViewKey::number(n)); }
        let name = self.t_normal(abi::OBJECT, key)?;
        // Converting an object to its property name may have run user code.
        if key.table_kind().is_some() {
            let Some(current) = self.typed_info(on) else { return self.raise(abi::TYPE) };
            *info = current;
        }
        let index = if let Some(short) = Short::of(name.word()) {
            ViewKey::from_bytes(short.bytes(), self.rules())
        } else {
            let Some(text) = self.text_raw(&name) else { return self.exhausted() };
            if text.symbol { return Ok(ViewKey::Name(name)); }
            self.try_storage(|| text.buffer.try_flatten().then_some(()))?;
            ViewKey::from_bytes(text.bytes(), self.rules())
        };
        Ok(index.unwrap_or(ViewKey::Name(name)))
    }

    #[cfg(feature = "aot-buffer")]
    fn t_view_field(&self, on: &Value, name: &Value) -> Res<Option<Prop>> {
        let Some(fields) = self.typed_fields(on) else { return Ok(None) };
        Ok(self.t_own_prop(&fields, name, self.hash(name)?))
    }

    /// The fields table is private storage. A getter sees the view, and
    /// checking ownership must never invoke user code.
    #[cfg(feature = "aot-buffer")]
    pub(super) fn t_view_own(&self, on: &Value, name: &Value, read: bool) -> Res<Option<Value>> {
        match self.t_view_field(on, name)? {
            Some(Prop::Plain(v) | Prop::Locked(_, v)) => Ok(Some(v)),
            Some(Prop::Getset(g)) if read && !g.get.is_nil() => self.t_call_getter(on, &g.get).map(Some),
            Some(Prop::Getset(_)) => Ok(Some(Value::NIL)),
            None => Ok(None),
        }
    }

    #[cfg(feature = "aot-buffer")]
    pub(super) fn t_view_accessor(&self, on: &Value, mut info: ViewInfo, key: &Value,
                                  get: Option<Value>, set: Option<Value>) -> Res<()> {
        let ViewKey::Name(name) = self.t_view_key(on, &mut info, key)? else { return self.raise(abi::TYPE) };
        if get.iter().chain(set.iter()).any(|f| !self.is_callable(f)) { return self.raise(abi::TYPE); }
        let new = self.t_view_field(on, &name)?.is_none();
        self.with_typed_fields(on, |fields| {
            self.t_store_accessors(fields, &name, get, set, None)?;
            // DefineAccessor does not carry descriptor flags. Apply the default
            // only to a new property and preserve an existing property's flags.
            if new { self.t_hide(fields, &name, true)?; }
            Ok(())
        })
    }

    #[cfg(feature = "aot-buffer")]
    fn t_view_inherited(&self, info: &ViewInfo, name: &Value) -> Res<Option<Prop>> {
        if info.proto.table_kind().is_none() { return Ok(None); }
        let hash = self.hash(name)?;
        self.t_walk(&info.proto, |holder| Ok(self.t_own_prop(holder, name, hash)))
    }

    /// A raw read asks only about own properties. An ordinary numeric miss
    /// reads undefined, including when a prototype has a matching name.
    #[cfg(feature = "aot-buffer")]
    fn t_view_read(&self, on: &Value, mut info: ViewInfo, key: &Value, want: Option<Want>) -> Res<Option<Value>> {
        let name = match self.t_view_key(on, &mut info, key)? {
            ViewKey::Number(index) => return match index.filter(|&i| i < self.typed_count(&info)) {
                Some(_) if want.is_some_and(|w| w.presence) => Ok(Some(Value::NIL)),
                Some(i) => self.typed_read(&info, i).map(Some),
                None => Ok(want.filter(|w| !w.presence).map(|_| Value::NIL)),
            },
            ViewKey::Name(name) => name,
        };
        if let Some(v) = self.t_view_own(on, &name, want.is_some_and(|w| !w.presence))? { return Ok(Some(v)); }
        let Some(want) = want else { return Ok(None) };
        match self.t_view_inherited(&info, &name)? {
            Some(_) if want.presence => Ok(Some(Value::NIL)),
            Some(Prop::Plain(v) | Prop::Locked(_, v)) => self.t_member(on, abi::OBJECT, v, want).map(Some),
            Some(Prop::Getset(g)) if g.get.is_nil() => Ok(Some(Value::NIL)),
            Some(Prop::Getset(g)) => self.t_call_getter(on, &g.get).map(Some),
            None => self.t_builtin(on, &name, want),
        }
    }

    #[cfg(feature = "aot-buffer")]
    fn t_view_write(&self, on: &Value, mut info: ViewInfo, key: &Value, value: Value) -> Res<()> {
        let name = match self.t_view_key(on, &mut info, key)? {
            ViewKey::Number(index) => return self.typed_index_write(on, &info, index, &value),
            ViewKey::Name(name) => name,
        };
        let property = match self.t_view_field(on, &name)? {
            None => self.t_view_inherited(&info, &name)?,
            own => own,
        };
        let readonly = match property {
            Some(Prop::Getset(g)) if !g.set.is_nil() => return self.t_call_setter(on, &g.set, value),
            Some(Prop::Getset(_) | Prop::Locked(..)) => true,
            Some(Prop::Plain(_)) => false,
            None => self.t_method_word(on, &name)?.is_some_and(|word| word & abi::PROPERTY != 0),
        };
        if readonly {
            return if self.rules().has(Rules::IGNORED_WRITES) { Ok(()) } else { self.raise(abi::TYPE) };
        }
        self.with_typed_fields(on, |fields| self.raw_set(fields, name, value))
    }

    fn t_find_plain(&self, on: &Value, key: &Value, want: Want) -> Res<Option<Value>> {
        let rules = self.rules();
        if on.tag() <= abi::HOLE {
            if want.space == Space::Field && key.is_text() {
                if let Some(v) = self.t_builtin(on, key, want)? { return Ok(Some(v)); }
            }
            let missing = rules.has(Rules::NIL_IS_EMPTY) || (want.space == Space::Field && rules.has(Rules::FIELD_ROLES));
            return if missing { Ok(None) } else { self.not_indexable(on, key) };
        }
        if on.is_text() && want.space == Space::Index {
            if let Some(i) = self.t_item_key(on, abi::LIST, rules, key)? {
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
            if info.text_indices(rules) { return self.t_view_read(on, info, key, Some(want)); }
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
        #[cfg(feature = "aot-fiber")]
        if let Some(own) = self.fiber_own(on) {
            if let Some(v) = self.t_find_apart(on, &own, key, want)? { return Ok(Some(v)); }
        }
        if let Some(fields) = on.with_function(|f| f.fields.clone()) {
            if fields.table_kind().is_some() {
                if let Some(v) = self.t_find(&fields, key, want, 1)? { return Ok(Some(v)); }
            }
            if rules.has(Rules::PROTOTYPE_FIELD) && self.text_of(key).is_some_and(|t| t.bytes() == b"prototype") {
                return if self.t_has_prototype(on) { self.t_function_prototype(on, key).map(Some) } else { Ok(None) };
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
        if key.is_text() { return self.t_builtin(on, key, want); }
        Ok(None)
    }

    /// Whether a function has a prototype for what it constructs, or a generator for what it gives.
    fn t_has_prototype(&self, on: &Value) -> bool {
        let Some(index) = on.with_function(|f| f.target.is_nil().then_some(f.index)).flatten() else { return false };
        self.state().module.functions.get(index as usize).is_none_or(|i| i.flags & (abi::ONLY_CALLED | abi::GENERATOR_BODY) != abi::ONLY_CALLED)
    }

    /// The property under `key` of `on`, which has its own ones and its prototype in the table `own`.
    #[cfg(feature = "aot-fiber")]
    fn t_find_apart(&self, on: &Value, own: &Value, key: &Value, want: Want) -> Res<Option<Value>> {
        match self.t_apart(own, key)? {
            None => Ok(None),
            Some(_) if want.presence => Ok(Some(Value::NIL)),
            Some(Prop::Plain(v) | Prop::Locked(_, v)) => self.t_member(on, abi::OBJECT, v, want).map(Some),
            Some(Prop::Getset(g)) => self.t_call_getter(on, &g.get).map(Some),
        }
    }

    #[cfg(feature = "aot-fiber")]
    fn t_apart(&self, own: &Value, key: &Value) -> Res<Option<Prop>> {
        let name = self.t_normal(abi::OBJECT, key)?;
        let hash = self.hash(&name)?;
        self.t_walk(own, |c| Ok(self.t_own_prop(c, &name, hash)))
    }

    /// The table with the properties of a function.
    pub(in crate::managed::dynamic) fn t_function_fields(&self, on: &Value) -> Res<Option<Value>> {
        let Some(fields) = on.with_function(|f| f.fields.clone()) else { return Ok(None) };
        if !fields.is_nil() { return Ok(Some(fields)); }
        let created = self.new_table(Table::new(abi::OBJECT))?;
        let keep = created.clone();
        on.change_function(|f| f.fields = keep);
        Ok(Some(created))
    }

    /// Convert a property descriptor before touching the destination.
    /// A missing half of an accessor preserves its old value. An explicit
    /// undefined removes that half. Never read a previous getter to
    /// determine presence, and never invoke a setter to define a value.
    pub(in crate::managed::dynamic) fn t_define_property(&self, on: &Value, key: &Value, descriptor: &Value) -> Res<()> {
        if on.tag() != abi::REF || descriptor.tag() != abi::REF { return self.raise(abi::TYPE); }
        let key = self.t_normal(abi::OBJECT, key)?;
        let Described { enumerable, configurable, writable, value, get, set } = self.t_described(descriptor)?;
        let accessor = get.is_some() || set.is_some();
        let data = writable.is_some() || value.is_some();
        if accessor && data { return self.raise(abi::TYPE); }
        let put = |table: &Value, name: &Value| {
            let Some((kind, flags)) = table.read_table(|t| (t.kind, t.flags)) else { return self.raise(abi::TYPE) };
            let name = self.t_normal(kind, name)?;
            let previous = self.t_raw(table, kind, &name)?;
            if let Raw::Text(text, property) = previous {
                if accessor || configurable == Some(true) || writable == Some(true)
                    || enumerable.is_some_and(|e| e != property.enumerable()) {
                    return self.raise(abi::TYPE);
                }
                if let Some(v) = &value {
                    let old = property.read(self, &text)?;
                    if !self.identical(&old, v) || old.as_num() == Some(0.0) && v.as_num().is_some_and(f64::is_sign_negative) {
                        return self.raise(abi::TYPE);
                    }
                }
                return Ok(());
            }
            let exists = !matches!(previous, Raw::Absent | Raw::Hole);
            if !exists && flags & CLOSED != 0 { return self.raise(abi::TYPE); }
            let was_visible = || exists && table.read_table(|t| {
                !t.hidden.iter().any(|k| self.identical(k, &name))
            }) == Some(true);
            let sealed = flags & SEALED != 0;
            let fixed = matches!(previous, Raw::Locked(false, _) | Raw::Getset(_, _, false)) || sealed;
            if fixed && (configurable == Some(true) || enumerable.is_some_and(|e| e != was_visible())) {
                return self.raise(abi::TYPE);
            }
            if let Raw::Locked(_, old) | Raw::Plain(old) = &previous {
                if fixed && accessor { return self.raise(abi::TYPE); }
                if flags & READONLY != 0 || fixed && matches!(previous, Raw::Locked(..)) {
                    if writable == Some(true) || value.as_ref().is_some_and(|v| {
                        !self.identical(old, v) || old.as_num() == Some(0.0)
                            && old.as_num().map(f64::is_sign_negative) != v.as_num().map(f64::is_sign_negative)
                    }) { return self.raise(abi::TYPE); }
                    return Ok(());
                }
            }
            if fixed && data && matches!(previous, Raw::Getset(..)) {
                return self.raise(abi::TYPE);
            }
            let visible = enumerable.unwrap_or_else(was_visible);
            if accessor || !data && configurable.is_some() && matches!(previous, Raw::Getset(..)) {
                self.t_store_accessors(table, &name, get, set, configurable.or((!exists).then_some(false)))?;
            } else if !exists || data || matches!(previous, Raw::Locked(..)) {
                // Converting an accessor starts with undefined and writable
                // false. Redefining data keeps each omitted attribute.
                let plain = matches!(previous, Raw::Plain(_));
                let v = match previous {
                    Raw::Plain(old) | Raw::Locked(_, old) => value.clone().unwrap_or(old),
                    _ => value.clone().unwrap_or(Value::NIL),
                };
                if writable.unwrap_or(plain) {
                    return self.t_define(table, &name, v, visible);
                }
                self.t_put_descriptor(table, kind, &name, Prop::Locked(configurable.unwrap_or(exists && !fixed), v))?;
            }
            self.t_hide(table, &name, !visible)
        };
        #[cfg(feature = "aot-buffer")]
        if let Some(mut info) = self.typed_info(on).filter(|v| v.text_indices(self.rules())) {
            return match self.t_view_key(on, &mut info, &key)? {
                ViewKey::Number(index) => {
                    if accessor || [configurable, enumerable, writable].contains(&Some(false))
                        || index.is_none_or(|i| i >= self.typed_count(&info)) {
                        return self.raise(abi::TYPE);
                    }
                    match value {
                        Some(v) => self.typed_index_write(on, &info, index, &v),
                        None => Ok(()),
                    }
                }
                ViewKey::Name(name) => self.with_typed_fields(on, |fields| put(fields, &name)),
            };
        }
        if let Some(fields) = self.t_collection_fields(on)? { return put(&fields, &key); }
        if let Some(fields) = self.t_function_fields(on)? { return put(&fields, &key); }
        put(on, &key)
    }

    /// The `prototype` of a function that has none yet: a fresh object that names the function.
    fn t_function_prototype(&self, on: &Value, key: &Value) -> Res<Value> {
        let proto = self.new_table(Table::new(abi::OBJECT))?;
        let name = self.new_text("constructor")?;
        self.t_define(&proto, &name, on.clone(), false)?;
        let Some(fields) = self.t_function_fields(on)? else { return self.raise(abi::TYPE) };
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
    pub(super) fn t_unhooked(&self, t: &Table, hook: Hook) -> bool {
        self.t_unhooked_properties(Properties::Table(t), hook)
    }

    pub(super) fn t_unhooked_properties(&self, source: Properties<'_>, hook: Hook) -> bool {
        self.t_unhooked_index(hook, match source {
            Properties::Bare(b, _) => b.proto_key() <= 1,
            Properties::Table(t) => t.proto.is_nil() && t.linear.is_empty(),
        })
    }

    fn t_unhooked_index(&self, hook: Hook, plain: bool) -> bool {
        let absent = self.state().module.hooks.get(hook as usize).is_none_or(|h| *h == abi::NONE);
        absent || plain && !self.rules().has(Rules::PROTOTYPE_FIELD)
    }

    /// An element present in a list, tuple or array part, when the general lookup would find just that.
    #[inline]
    pub(super) fn t_item(&self, on: &Value, key: &Value) -> Option<Value> {
        let index = match key.tag() { abi::INT | abi::INT32 | abi::NUM => key.as_index()?, _ => return None };
        on.read_stored_table(|kind, items, table| {
            if !matches!(kind, abi::LIST | abi::TUPLE | abi::MAP | abi::VALUE) { return None; }
            let plain = table.is_none_or(|t| t.proto.is_nil() && t.linear.is_empty());
            if !self.t_unhooked_index(Hook::GetIndex, plain) { return None; }
            let rules = self.rules();
            let at = item_at(layout(kind, rules), rules, items.len(), index)?;
            items.get(at).filter(|v| v.tag() != abi::HOLE).cloned()
        })?
    }

    /// Whether a key indexes only the hashed part of this map, unseen by prototypes and hooks: a
    /// number of a map without an array part, or a text that is no symbol and no name of the program.
    fn t_hashes(&self, t: &Table, key: &Value) -> bool {
        if t.kind != abi::MAP { return false; }
        let number = matches!(key.tag(), abi::INT | abi::INT32 | abi::NUM) && t.items.is_empty();
        let text = (key.tag() == abi::TEXT && key.word().aux & abi::TEXT_SYMBOL == 0 || key.tag() == abi::SHORT) && self.name_hint(key).is_none();
        (number || text) && !t.separate && t.keys.is_nil() && t.proto.is_nil() && t.linear.is_empty()
    }

    /// The value under a number or text in a map, when the general lookup would find just that.
    pub(super) fn t_entry(&self, on: &Value, key: &Value) -> Option<Value> {
        if self.rules().has(Rules::PROTOTYPE_FIELD) { return None; }
        on.read_properties(|source| {
            let Properties::Table(t) = source else { return None };
            if !self.t_hashes(t, key) { return None; }
            let number;
            let key = if key.is_text() { key } else {
                number = number_key(self.rules(), key);
                &number
            };
            let hash = self.hash(key).ok()?;
            match t.find(hash, |k| same_key(k, key)) {
                Some(at) => t.plain_value(at, None).filter(|v| v.tag() != abi::HOLE).cloned(),
                None => (!self.rules().has(Rules::MISSING_THROWS)).then_some(Value::NIL),
            }
        })?
    }

    /// Whether a text key of this map reaches its entries alone, unseen by prototypes and hooks.
    fn t_plain_map(&self, t: &Table) -> bool {
        t.kind == abi::MAP && !t.separate && t.keys.is_nil() && t.proto.is_nil() && t.linear.is_empty() && !self.rules().has(Rules::PROTOTYPE_FIELD)
    }

    /// Revalidate a per-name slot on every receiver. On a collision the
    /// regular hash and equality check can relocate it. Preserve the
    /// difference between an absent field and an intercepted access.
    pub(in crate::managed::dynamic) fn t_hint_at<'t>(
        &self, t: &'t Table, me: Handle, name: &Value, hint: &NameHint,
    ) -> Result<Option<(&'t Value, usize)>, ()> {
        self.t_hint_in(Properties::Table(t), me, name, hint)
    }

    fn t_hint_in<'t>(
        &self, t: Properties<'t>, me: Handle, name: &Value, hint: &NameHint,
    ) -> Result<Option<(&'t Value, usize)>, ()> {
        let at = hint.field.get() as usize;
        if let Some(value) = t.plain_value(at, Some(name)) { return Ok(Some((value, at))); }
        let Some(p) = t.find(hint.hash, |k| self.t_same(me, k, name)) else { return Ok(None) };
        let value = t.plain_value(p, None).ok_or(())?;
        hint.field.set(p as u32);
        Ok(Some((value, p)))
    }

    /// A positive own lookup by a constant text key can use the same
    /// checked name hint as a field read. Only a proven plain absence
    /// can skip the ordinary lookup, including inherited properties.
    pub(super) fn t_named_entry(&self, on: &Value, key: &Value, base: u32) -> Option<Value> {
        let (value, layout) = self.t_read_named(on, key, base, |v| v.cloned().unwrap_or_default())?;
        if let Some((shape, at)) = layout {
            let bucket = (key.word().aux >> abi::TEXT_NAME_SHIFT) & (abi::INDEX_SLOTS - 1);
            if let Some(site) = (base - 1).checked_add(bucket) {
                super::services::keep_layout(self, site as usize, shape, at as u32 + 1, Some(key));
            }
        }
        Some(value)
    }

    /// Reuse the same positive and negative checks for an owned service
    /// result or a read-only probe. An intercepted or unproved read never
    /// calls the projection. A proved absence calls it with None.
    pub(in crate::managed::dynamic) fn t_read_named<T>(
        &self, on: &Value, key: &Value, base: u32, read: impl FnOnce(Option<&Value>) -> T,
    ) -> Option<(T, Option<(u64, usize)>)> {
        let (_, hint) = self.name_hint(key)?;
        let me = on.handle()?;
        on.read_properties(|t| {
            if !matches!(t, Properties::Table(table) if self.t_plain_map(table))
                && !(t.object() && self.rules().has(Rules::FIELDS_ARE_KEYS) && self.t_unhooked_properties(t, Hook::GetIndex)) { return None; }
            match self.t_hint_in(t, me, key, hint).ok()? {
                Some((value, at)) if value.tag() != abi::HOLE => {
                    // Grown shapes are rooted separately for each kind.
                    // Exclude class layouts and any module index hook.
                    let cache = base != 0 && !self.rules().has(Rules::FIELD_ROLES)
                        && self.state().module.hooks[Hook::GetIndex as usize] == abi::NONE;
                    let layout = cache.then(|| t.cache_shape(at)).flatten().map(|shape| (shape, at));
                    Some((read(Some(value)), layout))
                }
                Some(_) => None,
                None => self.t_plain_name_miss(t, key, hint).then(|| (read(None), None)),
            }
        })?
    }

    /// Replace the plain value a plain map keeps under a text the program names, where the hint of
    /// that name points. False when the general store must decide.
    pub(super) fn t_set_named_entry(&self, on: &Value, key: &Value, value: &Value) -> bool {
        if value.is_nil() || value.tag() == abi::HOLE || !key.is_text() || key.tag() == abi::TEXT && key.word().aux & abi::TEXT_SYMBOL != 0 { return false; }
        let Some((_, hint)) = self.name_hint(key) else { return false };
        if self.rules().has(Rules::PROTOTYPE_FIELD) { return false; }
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
        if rules.has(Rules::PROTOTYPE_FIELD) || value.is_nil()
            || on.read_table(|t| !t.frozen() && self.t_hashes(t, key)) != Some(true) { return false; }
        let key = number_key(rules, key);
        // The first element of an array part, and a number that is not one.
        let number = !matches!(key.tag(), abi::TEXT | abi::SHORT);
        if number && (key.as_num().is_none_or(f64::is_nan) || layout(abi::MAP, rules) == Layout::Array && key.as_index() == Some(1)) { return false; }
        let Ok(hash) = self.hash(&key) else { return false };
        let old = on.with_table(|t| t.put_checked(hash, &key, Prop::Plain(value.clone()), |k| same_key(k, &key), true));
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
            if let Some(at) = item_at(lay, rules, t.items.len(), index) {
                let kind = t.kind;
                let slot = t.items.get(at).filter(|v| v.tag() != abi::HOLE)?;
                let value = kept_kind(rules, kind, slot, value.clone());
                return Some(t.items.replace(at, value));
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
        match self.t_find(on, key, Want { space: Space::Index, ..Want::FIELD }, 0)? {
            Some(v) => Ok(v),
            None => self.t_absent(on, key),
        }
    }

    pub(in crate::managed::dynamic) fn has_attribute(&self, on: &Value, name: &Value) -> Res<bool> {
        let rules = self.rules();
        if rules.has(Rules::PROTOTYPE_FIELD) {
            if let Some(h) = self.hook(on, Hook::Contains) {
                let found = self.call_value(&h, vec![on.clone(), name.clone()])?;
                return self.truthy(&found);
            }
            if rules.has(Rules::FIELDS_ARE_KEYS) && !rules.has(Rules::FIELD_ROLES) {
                let found = self.t_find(on, name, Want::PRESENT, 0)?.is_some();
                // Looks for what the program added, which tells the quick way later that there is nothing.
                if !found && name.as_index().is_some() { self.t_added_to(on)?; }
                self.t_keep_presence(on, name, found);
                return Ok(found);
            }
        }
        Ok(self.lookup(on, name)?.is_some())
    }

    pub fn lookup(&self, on: &Value, name: &Value) -> Res<Option<Value>> {
        self.t_find(on, name, Want::FIELD, 0)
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
        if let Some(v) = self.t_find(on, name, Want { call: called, ..Want::FIELD }, 0)? {
            if v.tag() != abi::HOLE { return Ok(v); }
        }
        match self.global_by_role(Hook::Absent)? {
            Some(function) => self.call_value(&function, vec![on.clone(), name.clone()]),
            None => self.missing_field(on, name),
        }
    }

    /// The field `name`. With `called` it is only called with `on` as its receiver.
    pub(super) fn t_field(&self, on: &Value, name: &Value, called: bool) -> Res<Value> {
        match self.t_find(on, name, Want { call: called, ..Want::FIELD }, 0)? {
            Some(v) => Ok(v),
            None if self.closed_class(on) => self.absent_class_key(name),
            None if self.rules().has(Rules::MISSING_THROWS) => self.missing_field(on, name),
            None => Ok(Value::NIL),
        }
    }

    /// The function a method call on `on` runs. The receiver is passed first.
    pub(super) fn t_method(&self, on: &Value, name: &Value) -> Res<Value> {
        match self.t_find(on, name, Want { call: true, ..Want::FIELD }, 0)? {
            Some(v) => Ok(v),
            None if self.closed_class(on) => self.absent_class_key(name),
            None if self.rules().has(Rules::MISSING_THROWS) => self.missing_field(on, name),
            None => Ok(Value::NIL),
        }
    }

    pub fn raw_get(&self, on: &Value, key: &Value) -> Res<Option<Value>> {
        self.raw_member(on, key, false)
    }

    /// Accessors have an own descriptor even though a raw value read
    /// cannot return one. Neither operation may invoke the getter.
    pub(in crate::managed::dynamic) fn has_own(&self, on: &Value, key: &Value) -> Res<bool> {
        let fields = on.collection_fields();
        Ok(self.raw_member(fields.as_ref().unwrap_or(on), key, true)?.is_some())
    }

    /// What `on` itself has under `key`: whether enumeration sees it, then its value or its getter and setter.
    pub(in crate::managed::dynamic) fn t_own_entry(&self, on: &Value, key: &Value) -> Res<Option<Vec<Value>>> {
        let fields = on.collection_fields();
        let on = fields.as_ref().unwrap_or(on);
        let Some((kind, _)) = self.t_shape(on) else {
            let fields = on.with_function(|f| f.fields.clone()).filter(|f| f.table_kind().is_some());
            return match fields {
                Some(fields) => self.t_own_entry(&fields, key),
                None => Ok(self.raw_member(on, key, false)?.map(|v| vec![Value::bool(true), v])),
            };
        };
        let norm = self.t_normal(kind, key)?;
        let raw = self.t_raw(on, kind, &norm)?;
        if matches!(raw, Raw::Absent | Raw::Hole) { return Ok(None); }
        if let Raw::Text(text, property) = raw {
            return Ok(Some(vec![Value::bool(property.enumerable()), property.read(self, &text)?, Value::bool(false), Value::bool(false)]));
        }
        let norm = self.t_position_name(on, kind, &norm)?.unwrap_or(norm);
        let (hash, me) = (self.hash(&norm)?, on.handle());
        let hidden = me.is_some_and(|me| on.read_table(|t| t.hides(hash, |k| self.t_same(me, k, &norm))) == Some(true));
        Ok(Some(match raw {
            Raw::Getset(get, set, true) => vec![Value::bool(!hidden), get, set],
            Raw::Getset(get, set, false) => vec![Value::bool(!hidden), get, set, Value::bool(false)],
            Raw::Plain(v) => vec![Value::bool(!hidden), v],
            Raw::Locked(c, v) => vec![Value::bool(!hidden), v, Value::bool(false), Value::bool(c)],
            _ => return Ok(None),
        }))
    }

    fn raw_member(&self, on: &Value, key: &Value, presence: bool) -> Res<Option<Value>> {
        let Some((kind, _)) = self.t_shape(on) else {
            #[cfg(feature = "aot-buffer")]
            if let Some(info) = self.typed_info(on).filter(|v| v.text_indices(self.rules())) {
                return self.t_view_read(on, info, key, None);
            }
            let fields = on.with_function(|f| f.fields.clone()).filter(|f| f.table_kind().is_some());
            #[cfg(feature = "aot-fiber")]
            let fields = fields.or_else(|| self.fiber_own(on));
            return fields.map_or(Ok(None), |fields| self.raw_member(&fields, key, presence));
        };
        if kind == abi::MAP && key.tag() == abi::REF {
            if let Some(value) = self.t_object_entry(on, key) { return Ok(Some(value)); }
        }
        let norm = self.t_normal(kind, key)?;
        Ok(match self.t_raw(on, kind, &norm)? {
            Raw::Plain(v) | Raw::Locked(_, v) => Some(v),
            Raw::Getset(..) | Raw::Text(..) if presence => Some(Value::NIL),
            Raw::Text(text, property) => Some(property.read(self, &text)?),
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
            Some(v) => Some((v.clone(), core::ptr::from_ref(v) as usize as u64, t.replaceable() && !t.declares(v))),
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

    /// [`Context::global_at_hint`], which compiled code finds by itself from now on.
    pub(super) fn known_global(&self, constant: u32) -> Option<Value> {
        let (v, cell, replaces) = self.global_at_hint(constant)?;
        if cell != 0 { self.keep_global(constant, cell, replaces); }
        Some(v)
    }

    /// Keep where the value of the global that constant `constant` names is, `cell`, for compiled
    /// code, until the globals change. With `replaces` it may replace that value there.
    fn keep_global(&self, constant: u32, cell: u64, replaces: bool) {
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

    /// Replace the plain entry `key` of `on` itself, also when that is frozen. False when it has none.
    pub(in crate::managed::dynamic) fn t_replace_own(&self, on: &Value, key: &Value, value: Value) -> Res<bool> {
        let Some((kind, _)) = self.t_shape(on) else { return Ok(false) };
        let norm = self.t_normal(kind, key)?;
        if !matches!(self.t_raw(on, kind, &norm)?, Raw::Plain(_)) { return Ok(false); }
        self.t_store(on, kind, &norm, value)?;
        Ok(true)
    }

    /// Store under a normalized key, ignoring accessors and hooks.
    pub(super) fn t_store(&self, on: &Value, kind: u32, key: &Value, value: Value) -> Res<()> {
        let rules = self.rules();
        if kind == abi::CLASS && rules.has(Rules::FIELD_ROLES) { self.t_note_class_store(on, key, &value); }
        let lay = layout(kind, rules);
        let removes = rules.has(Rules::NIL_REMOVES) && value.is_nil();
        let mut value = value;
        let spelling = self.t_position_name(on, kind, key)?;
        let key = spelling.as_ref().unwrap_or(key);
        if lay != Layout::Hashed {
            if let Some(i) = self.t_item_key(on, kind, rules, key)? {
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
            match on.with_entry(|| Some(hint.hash), |t| t.replace_at(hint.field.get() as usize, key, value)) {
                None => return self.raise(abi::TYPE),
                Some(Ok(old)) => { drop(old); return Ok(()); }
                Some(Err(v)) => value = v,
            }
        }
        // Raw stores and definitions also have to respect implied data properties.
        match on.read_table(|t| {
            if let Some(text) = t.text_elements() { return Err(text.clone()); }
            Ok(t.declared_named(|k| self.t_same(me, k, key)).cloned())
        }) {
            Some(Ok(Some(to))) => value = self.t_to_declared(&to, value)?,
            Some(Err(text)) if self.t_text_property(&text, key)?.is_some() => return self.raise(abi::TYPE),
            _ => {}
        }
        let (hash, stored) = self.t_hashing(on, key)?;
        let absent = || on.read_table(|t| t.find(hash, |k| self.t_same(me, k, key)).is_none()) == Some(true);
        let named = self.name_hint(key).is_some();
        // A text made at run time names the same field as the constant that spells it.
        let spelled = || on.read_table(|t| t.kind == abi::OBJECT && t.map.is_empty()) == Some(true) && key.is_text() && !super::super::text::is_symbol(key);
        let name = if removes || stored.is_some() || !(named || spelled()) || !absent() { None }
            else if named { Some(key.clone()) } else { self.name_of_text(key) };
        if let Some(name) = name {
            value = match self.t_grow(on, &name, hash, value)? {
                Ok(()) => return Ok(()),
                Err(v) => v,
            };
        }
        let key = stored.as_ref().unwrap_or(key);
        let prop = (!removes).then(|| Prop::Plain(value));
        let old = on.with_entry(|| (key.is_text() && stored.is_none()).then_some(hash), |t| match prop {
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
        let Some(kind) = on.read_table(|t| (!t.separate && t.fixed.is_none() && t.map.is_empty()).then_some(t.kind)) else { return Ok(Err(value)) };
        let spare = match kind.and_then(|k| self.t_root(k)) {
            Some(root) => match on.first_fields(root) {
                Some(f) => Some(f),
                None => return Ok(Err(value)),
            },
            None => None,
        };
        let mut value = Some(value);
        let grown = on.with_entry(|| Some(hash), |t| {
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
        let found = self.t_find(on, name, Want::FIELD, 0)?;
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

    /// A new table of `kind` holding the `count` pairs starting at `base`, on the lasting shape their
    /// keys reach in order, as storing them one by one would end. None when a key is no name of the
    /// program or repeats, or a value would remove its key.
    pub(in crate::managed::dynamic) fn t_new_shaped(
        &self, kind: u32, count: usize, r: &Regs, base: u32,
    ) -> Res<Option<Value>> {
        let Some(shape) = self.t_literal_shape(kind, count, r, base) else { return Ok(None) };
        // An object without fields yet mostly gets some.
        let room = if count == 0 && kind == abi::OBJECT { FIRST_ROOM } else { count };
        let mut table = self.fielded_table(kind, &shape, room)?;
        table.fill((0..count).map(|i| r.get(base + 2 * i as u32 + 1)));
        Ok(Some(self.new_fielded(table)))
    }

    /// A new object with the fields `names`, no two of which are the same, and these values.
    pub(in crate::managed::dynamic) fn new_record<const N: usize>(&self, names: &[Value; N], values: [Value; N]) -> Res<Value> {
        let removes = self.rules().has(Rules::NIL_REMOVES) && values.iter().any(Value::is_nil);
        let shape = names.iter().try_fold(self.t_root(abi::OBJECT).filter(|_| !removes).cloned(), |shape, name| {
            let (_, hint) = self.name_hint(name)?;
            self.t_next_shape(&shape?, name, hint).map(Some)
        });
        if let Some(Some(shape)) = shape {
            let mut table = self.fielded_table(abi::OBJECT, &shape, N)?;
            table.fill(values.into_iter());
            return Ok(self.new_fielded(table));
        }
        let object = self.new_list(abi::OBJECT, Vec::new())?;
        for (name, value) in names.iter().zip(values) { self.set_field(&object, name, value)?; }
        Ok(object)
    }

    /// Resolve the complete layout before reserving slots or cloning register values.
    /// A miss on a late key must not acquire and then discard every preceding value.
    fn t_literal_shape(&self, kind: u32, count: usize, r: &Regs, base: u32) -> Option<Rc<Shape>> {
        if count == 0 { return self.t_root(kind).cloned(); }
        if count > MAX_GROWN { return None; }
        let key_at = |i: usize| base + 2 * i as u32;
        let hint_at = |i| r.peek(key_at(i), |key| self.name_hint(key).map(|(_, hint)| hint));
        let first = hint_at(0)?;
        if self.rules().has(Rules::NIL_REMOVES) && (0..count).any(|i| r.peek(key_at(i) + 1, Value::is_nil)) {
            return None;
        }
        // name_hint checked the first key against its module constant. Only a layout
        // starting with that very key is installed here, so compare the remaining names.
        for (cached_kind, shape) in first.literals.borrow().iter() {
            if *cached_kind == kind && shape.names.len() == count
                && (1..count).all(|i| r.peek(key_at(i), |key| shape.names[i].same(key))) {
                debug_assert!(r.peek(base, |key| shape.names[0].same(key)));
                return Some(shape.clone());
            }
        }
        let mut shape = self.t_root(kind)?.clone();
        for i in 0..count {
            let hint = if i == 0 { first } else { hint_at(i)? };
            shape = r.peek(key_at(i), |key| self.t_next_shape(&shape, key, hint))?;
        }
        drop(keep_hint(&first.literals, (kind, shape.clone()), |_| false));
        Some(shape)
    }

    /// Layout transitions only describe a new own name, independent of
    /// prototype or assignment policy. Name hints are module constants,
    /// and a grown shape keeps the address used as the transition key.
    pub(super) fn t_next_shape(&self, shape: &Rc<Shape>, name: &Value, hint: &NameHint) -> Option<Rc<Shape>> {
        let from = Rc::as_ptr(shape) as usize as u64;
        if let Some((_, next)) = hint.steps.borrow().iter().find(|(at, _)| *at == from) {
            return Some(next.clone());
        }
        if shape.names.iter().enumerate().any(|(i, n)| {
            shape.grown.as_ref().is_none_or(|g| g.0.get(i) == Some(&hint.hash))
                && (n.same(name) || self.identical(n, name))
        }) { return None; }
        let next = shape.with(name, hint.hash)?;
        drop(keep_hint(&hint.steps, (from, next.clone()), |(at, _)| *at == from));
        Some(next)
    }

    /// Enumerable definitions add own data even when a prototype has a
    /// setter. Replacements, dictionaries and descriptor changes still
    /// use the full definition path. No speculative field is published.
    pub(super) fn t_define_step(&self, on: &Value, name: &Value, value: Value) -> Result<(), Value> {
        let Some((_, hint)) = self.name_hint(name) else { return Err(value) };
        if !name.is_text() || value.tag() == abi::HOLE
            || value.is_nil() && self.rules().has(Rules::NIL_REMOVES) { return Err(value); }
        let mut value = Some(value);
        if let Some((shape, _, _)) = bare::seen(on) {
            let Some(next) = self.t_next_shape(&bare::lasting(shape).share(), name, hint) else { return Err(value.unwrap_or(Value::NIL)) };
            match value.take().map(|v| bare::append(on, &next, v)) {
                Some(Ok(slot)) => { hint.field.set(slot as u32); return Ok(()); }
                Some(Err(v)) => value = Some(v),
                None => {}
            }
        }
        let slot = on.add_to_table(Some(hint.hash), |t| {
            if t.kind != abi::OBJECT || t.frozen() || !t.map.is_empty() || !t.hidden.is_empty()
                || t.flags & (READONLY | SEALED | CLOSED | BOXED) != 0 || !t.keys.is_nil() || t.weak != 0 { return None; }
            let f = t.fixed.as_mut()?;
            if !f.shape.grown.as_ref().is_some_and(|g| g.1 == abi::OBJECT) { return None; }
            let next = self.t_next_shape(&f.shape.share(), name, hint)?;
            match f.append(&next, value.take()?) {
                Ok(at) => Some(at),
                Err(v) => { value = Some(v); None }
            }
        });
        match slot {
            Some(slot) => { hint.field.set(slot as u32); Ok(()) }
            None => Err(value.unwrap_or(Value::NIL)),
        }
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

    /// The shape an object gets by storing fields under `names`, each a name of the program, in this
    /// order. None when one is anything else, a position, or there twice.
    pub(in crate::managed::dynamic) fn t_shape_named(&self, names: &[Value]) -> Option<Rc<Shape>> {
        let mut shape = self.t_root(abi::OBJECT)?.clone();
        for name in names {
            let (_, hint) = self.name_hint(name).filter(|_| super::keys::ordinary_name(name))?;
            shape = self.t_next_shape(&shape, name, hint)?;
        }
        Some(shape)
    }

    /// An object of the fields `keys`, which are texts, with `values` all in its hashed part. The last value of a
    /// name that is there twice counts.
    #[cfg(feature = "aot-json")]
    pub(in crate::managed::dynamic) fn t_dictionary(&self, members: impl ExactSizeIterator<Item = (Value, Value)>) -> Res<Value> {
        let mut table = Table::new(abi::OBJECT);
        if !table.reserve_entries(members.len()) { return self.exhausted(); }
        for (key, value) in members {
            let hash = self.hash(&key)?;
            if matches!(table.put(hash, &key, Prop::Plain(value), |k| k.same(&key) || self.identical(k, &key)), Old::Full) { return self.exhausted(); }
        }
        self.new_table(table)
    }

    /// `on.name`, for the constant `name`, when its hint points at a plain field of `on`, or of the
    /// tables that answer for the fields `on` lacks, and nothing answers a read before those do.
    pub(super) fn t_read_hinted(&self, on: &Value, name: &Value) -> Option<Value> {
        self.t_read_hops(on, name, false).map(|(v, _, _)| v)
    }

    /// A plain get may also return the language abstraction for a missing field.
    pub(super) fn t_read_site(&self, on: &Value, name: &Value) -> Option<(Value, Option<(u64, u32)>)> {
        self.t_read_hops(on, name, true).map(|(v, site, _)| (v, site))
    }

    /// The method `on.name` from the cache of site `site`, and whether the receiver is passed,
    /// when the cache holds for `on`.
    pub(super) fn method_at_site(&self, site: usize, on: &Value, _called: bool) -> Option<(Value, bool)> {
        let sites = self.state().methods.borrow();
        let s = sites.get(site)?;
        if s.slot != 0 { return None; }
        #[cfg(target_pointer_width = "64")]
        if s.own_native != 0 {
            return (_called && on.read_table(|t| t.direct.own_native) == Some(s.own_native))
                .then(|| (s.function.clone(), false));
        }
        let changes = table::changes();
        if changes == u32::MAX { return None; }
        #[cfg(target_pointer_width = "64")]
        if s.key == abi::VERSIONED_PROTO {
            let version = on.read_table(|t| t.direct.own_native)?;
            return (version != 0 && s.shape == u64::from(version) && s.changes == changes)
                .then(|| (s.function.clone(), true));
        }
        let (shape, key, proto) = on.read_table(|t| site_key(t, on))??;
        ((s.shape, s.key) == (shape, key) && s.changes == changes && s.proto.handle() == proto).then(|| (s.function.clone(), s.passes != 0))
    }

    /// Whether `site` keeps something, which then was for another receiver.
    pub(super) fn site_taken(&self, site: usize) -> bool {
        self.state().methods.borrow().get(site).is_some_and(|s| !s.function.is_nil() || s.slot != 0)
    }

    /// GetCalled reads the function alone. Keep a versioned native or the
    /// location of an own field. Different instances of a layout may have
    /// different closures and a replacement need not change its shape.
    pub(super) fn t_read_called(&self, site: Option<usize>, on: &Value, name: &Value) -> Option<Value> {
        if let Some(kind) = own_nothing(on) { return self.t_cached_method(kind, name); }
        let (function, own, _hops) = self.t_read_hops(on, name, false)?;
        if let Some(site) = site.filter(|_| !self.rules().has(Rules::FIELD_ROLES)) {
            #[cfg(target_pointer_width = "64")]
            if _hops == 0 && function.tag() == abi::NATIVE {
                if let Some(own_native) = self.native_version(on, false) {
                    self.install_method(site, MethodSite { function: function.clone(), own_native, ..MethodSite::default() });
                    return Some(function);
                }
            }
            if let Some((shape, slot)) = own {
                self.install_method(site, MethodSite { shape, slot: slot + 1, ..MethodSite::default() });
            }
        }
        Some(function)
    }

    /// Issue one token per version of a table, shared by all its GetCalled sites. Watching
    /// closes in-place field stores. Refreshing the view invalidates the token, even if the
    /// layout and the receiver's address stay unchanged. Exhaustion leaves lookups uncached.
    #[cfg(target_pointer_width = "64")]
    pub(super) fn native_version(&self, on: &Value, absent: bool) -> Option<u32> {
        on.change_table(|t| self.version_of(t, absent))
    }

    #[cfg(target_pointer_width = "64")]
    fn version_of(&self, t: &mut Table, absent: bool) -> Option<u32> {
        // A weak sweep can remove a property, never add one. Only the
        // absence proof can use this token on a weak table.
        if !matches!(t.kind, abi::MAP | abi::SET | abi::OBJECT) || t.scope || (!absent && (t.weak != 0 || t.separate)) || !t.properties.is_nil() || !t.keys.is_nil()
            || t.opaque || !t.linear.is_empty() || !t.hidden.is_empty() || !t.items.is_empty() {
            return None;
        }
        let held = t.direct.own_native;
        let shared = self.state().library_tokens.iter().any(|token| token.get() == held);
        // A token given for what the table lacks says nothing about the fields it has, whose
        // values compiled code may have replaced since: those need a watched table.
        if held == 0 || shared || !absent && t.flags & WATCHED == 0 {
            let next = self.next_version()?;
            if !absent { t.watch(Some(&[])); }
            t.expose();
            t.direct.own_native = next;
        }
        Some(t.direct.own_native)
    }

    #[cfg(target_pointer_width = "64")]
    fn next_version(&self) -> Option<u32> {
        let last = &self.state().own_native;
        let next = last.get().checked_add(1).filter(|&next| next != abi::NONE)?;
        last.set(next);
        Some(next)
    }

    /// The token under which a site keeps the library method of the map or set `on` whose name has the
    /// hash `hash`, which neither `on` nor its prototypes hold. Every map without a prototype and
    /// without an entry named like any library method has one token, and every such set another, so
    /// a site that meets many of them finds the method for all. Others get a token of their own.
    ///
    /// Adding such a name takes the token away. The table is not watched: writes to it are frequent,
    /// and a count of [`table::changes`] would drop every cached method of the program.
    #[cfg(target_pointer_width = "64")]
    fn library_version(&self, on: &Value, hash: u64) -> Option<u32> {
        let common = if self.t_names_library(hash) { self.t_library_token(on) } else { None };
        common.or_else(|| self.native_version(on, true))
    }

    /// The token that the map or set `on` shares with all of its kind that hold no name of the library, which it
    /// has from now on. None when it cannot have that.
    #[cfg(target_pointer_width = "64")]
    pub(super) fn t_library_token(&self, on: &Value) -> Option<u32> {
        let kind = on.read_table(|t| {
            let common = matches!(t.kind, abi::MAP | abi::SET) && !t.frozen() && t.flags & WATCHED == 0 && t.proto.is_nil()
                && t.linear.is_empty() && t.keys.is_nil() && t.hidden.is_empty() && t.items.is_empty() && t.fixed.is_none() && !t.scope && !t.opaque;
            common.then_some(t.kind)
        }).flatten().filter(|_| self.t_unnamed(on))?;
        let at = usize::from(kind == abi::SET);
        let token = &self.state().library_tokens[at];
        if token.get() == 0 {
            token.set(self.next_version()?);
            // Compiled code reads the bytes of an index in their order.
            if cfg!(target_endian = "little") && self.t_keys_are_words(kind) { self.state().activations.set_ready(kind == abi::SET, token.get()); }
        }
        on.edit_table(|t| t.direct.own_native = token.get());
        Some(token.get())
    }

    /// Look `on.name` up for method call site `site`, and cache what it finds when that came
    /// from a prototype through plain fields alone.
    pub(super) fn t_method_for_site(&self, site: usize, on: &Value, name: &Value) -> Option<Value> {
        let (function, hops, through_hooks) = match self.t_read_hops(on, name, false) {
            Some((function, _, hops)) => (function, hops, true),
            None => (self.t_class_method(on, name)?, 1, false),
        };
        // An own field holds for this receiver alone, which only a class is kept as.
        if hops > 0 || on.table_kind() == Some(abi::CLASS) {
            self.keep_method(site, on, &function, true, name, |l, names| if through_hooks { l.t_watch_lookup(on, hops, names) } else { l.t_watch_classes(on, names) });
        }
        Some(function)
    }

    /// What the parent of `home` has or inherits under `name` as a plain field, kept for site `site` as what objects
    /// with that parent as their prototype inherit.
    pub(super) fn t_inherited_for_site(&self, site: usize, home: &Value, name: &Value) -> Option<Value> {
        if self.rules().has(Rules::FIELD_ROLES) || !self.rules().has(Rules::PROTOTYPE_FIELD) { return None; }
        let parent = home.read_table(|t| t.proto.clone())?;
        if !matches!(parent.table_kind(), Some(abi::OBJECT | abi::CLASS)) { return None; }
        let (value, hops) = match self.t_read_hops(&parent, name, false) {
            Some((value, _, hops)) => (value, Some(hops)),
            None => (self.t_class_method(&parent, name)?, None),
        };
        let hash = self.hash(name).ok()?;
        let names = Some(&[hash, self.hook_name(Hook::GetMissing)][..]);
        watch_table(&parent, names);
        let changes = table::changes();
        let watched = hops.map_or_else(|| self.t_watch_classes(&parent, names), |hops| self.t_watch_lookup(&parent, hops, names));
        if watched && changes != u32::MAX {
            let key = table::proto_key(&parent);
            self.install_method(site, MethodSite { key, function: value.clone(), changes, passes: 1, proto: parent, ..MethodSite::default() });
        }
        Some(value)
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
        self.keep_record(site, on, &Value::NIL, false, at as u32 + 1, name, |l, names| l.t_watch_classes(on, names));
        Some(value)
    }

    /// The method `name` that the map or set `on` finds without holding a field of that name: the one of the library, or
    /// a plain field of what it inherits from. Kept for call site `site` under the token of `on`.
    #[cfg(target_pointer_width = "64")]
    fn map_method_site(&self, site: usize, on: &Value, name: &Value) -> Option<Value> {
        let rules = self.rules();
        if !rules.has(Rules::FIELDS_ARE_KEYS) || rules.has(Rules::FIELD_ROLES)
            || self.name_hint(name).is_none() { return None; }
        let kind = on.table_kind().filter(|kind| matches!(*kind, abi::MAP | abi::SET))?;
        let entries_are_fields = match on.collection_fields() {
            Some(fields) if !fields.is_nil() => return None,
            None if !matches!(self.t_raw(on, kind, name).ok()?, Raw::Absent) => return None,
            fields => fields.is_none(),
        };
        let hash = self.hash(name).ok()?;
        let library = self.t_method_word(on, name).ok()?
            .filter(|&word| word & abi::PROPERTY == 0 && Intrinsic::from_id(word).is_some())
            .map(|id| (Value::native_method(id), Value::method_of(if kind == abi::MAP { abi::ON_MAP } else { abi::ON_SET }, id)));
        let mut method = library.as_ref().map(|(method, _)| method.clone());
        if rules.has(Rules::PROTOTYPE_FIELD) {
            let inherited = self.t_walk_from(on, |holder| {
                let found = self.t_own_prop(holder, name, hash);
                watch_table(holder, Some(&[hash, self.hook_name(Hook::GetMissing)]));
                Ok(found)
            }).ok()?;
            match inherited {
                None => {}
                // The prototype of all maps can hold the method of the library itself.
                Some(Prop::Plain(v)) if library.as_ref().is_some_and(|(_, held)| v.word() == held.word()) => {}
                // The token tells of new entries only when the library has a method of the name.
                Some(Prop::Plain(v)) if self.t_is_function(&v) && (library.is_some() || !entries_are_fields) => method = Some(v),
                Some(_) => return None,
            }
        }
        let method = method?;
        let version = self.library_version(on, hash)?;
        self.install_versioned(site, version, &method);
        Some(method)
    }

    /// The library method `name` of the object `on`, when neither `on` nor anything it inherits from has a field of that
    /// name. Call site `site` keeps it for all objects of the same shape and prototype, or for one without a shape until
    /// that gets another name.
    fn object_library_site(&self, site: usize, on: &Value, name: &Value) -> Option<Value> {
        let rules = self.rules();
        if !rules.has(Rules::FIELDS_ARE_KEYS) || rules.has(Rules::FIELD_ROLES) || !rules.has(Rules::PROTOTYPE_FIELD)
            || self.name_hint(name).is_none() || !self.steps_as_declared() { return None; }
        let shaped = on.read_table(|t| {
            let plain = t.kind == abi::OBJECT && t.linear.is_empty() && t.keys.is_nil() && t.proto.tag() != abi::NULL && t.flags & BOXED == 0;
            plain.then(|| t.shaped_alone())
        })??;
        let id = self.t_method_word(on, name).ok()?.filter(|word| word & abi::PROPERTY == 0)?;
        Intrinsic::from_id(id)?;
        let hash = self.hash(name).ok()?;
        if self.t_own_prop(on, name, hash).is_some()
            || self.t_walk_from(on, |holder| Ok(self.t_own_prop(holder, name, hash))).ok()?.is_some() { return None; }
        let method = Value::native_method(id);
        if shaped {
            self.keep_method(site, on, &method, true, name, |l, names| l.t_watch_classes(on, names));
            return Some(method);
        }
        #[cfg(target_pointer_width = "64")]
        if let Some(version) = self.native_version(on, true).filter(|_| self.t_watch_classes(on, Some(&[hash]))) {
            self.install_versioned(site, version, &method);
        }
        Some(method)
    }

    /// Keep the library method `method` for site `site` and tables with the token `version`.
    #[cfg(target_pointer_width = "64")]
    fn install_versioned(&self, site: usize, version: u32, method: &Value) {
        let changes = table::changes();
        if changes == u32::MAX { return; }
        self.install_method(site, MethodSite {
            shape: u64::from(version), key: abi::VERSIONED_PROTO, function: method.clone(),
            changes, passes: 1, ..MethodSite::default()
        });
    }

    /// The library method `name` of a container of the library shape, kept for call site `site`.
    /// Such a container has no field of that name and inherits nothing, in every language.
    pub(super) fn t_library_for_site(&self, site: usize, on: &Value, name: &Value) -> Option<Value> {
        let keys = self.rules().has(Rules::FIELDS_ARE_KEYS);
        if !name.is_text() { return None; }
        let Some(shape) = on.read_table(|t| t.direct.shape) else {
            if let Some(method) = self.t_function_site(site, on, name) { return Some(method); }
            #[cfg(all(feature = "aot-buffer", target_pointer_width = "64"))]
            return self.t_view_method_site(site, on, name);
            #[cfg(not(all(feature = "aot-buffer", target_pointer_width = "64")))]
            return None;
        };
        // An empty map has the library shape, but only until its first entry comes in.
        #[cfg(target_pointer_width = "64")]
        if let Some(method) = self.map_method_site(site, on, name) { return Some(method); }
        if let Some(method) = self.object_library_site(site, on, name) { return Some(method); }
        if !table::library_shape(shape, keys) { return None; }
        let id = self.t_method_word(on, name).ok()?.filter(|word| word & abi::PROPERTY == 0)?;
        let method = Value::native_method(id);
        self.keep_method(site, on, &method, true, name, |_, _| true);
        Some(method)
    }

    /// The library shape of the container `on`, when its field `name` is its length.
    pub(super) fn t_library_length(&self, on: &Value, name: &Value) -> Option<u64> {
        let shape = on.read_table(|t| t.direct.shape)?;
        if !name.is_text() || !table::library_shape(shape, self.rules().has(Rules::FIELDS_ARE_KEYS)) { return None; }
        (self.t_method_word(on, name).ok()?? == Intrinsic::Length as u32 | abi::PROPERTY).then_some(shape)
    }

    /// What the library gives a live view under `name`, when `takes` accepts the method word, and the
    /// record of a site for every view of the same prototype. The prototype lookup uses the same
    /// named-key rules as t_view_read and never invokes an accessor.
    #[cfg(all(feature = "aot-buffer", target_pointer_width = "64"))]
    fn t_view_site(&self, on: &Value, name: &Value, takes: impl FnOnce(u32) -> bool) -> Option<(u32, MethodSite)> {
        let mut info = self.typed_info(on)?;
        if !info.text_indices(self.rules()) || !name.is_text() || self.typed_fields(on).is_some() { return None; }
        let ViewKey::Name(key) = self.t_view_key(on, &mut info, name).ok()? else { return None };
        let word = self.t_method_word(on, &key).ok()??;
        if !takes(word) || self.t_view_inherited(&info, &key).ok()?.is_some() { return None; }
        let names = [self.hash(&key).ok()?, self.hook_name(Hook::GetMissing)];
        self.t_walk(&info.proto, |holder| { watch_table(holder, Some(&names)); Ok(None::<()>) }).ok()?;
        let changes = table::changes();
        if changes == u32::MAX { return None; }
        Some((word, MethodSite {
            shape: abi::PACKED_SHAPE, key: table::proto_key(&info.proto), changes,
            proto: info.proto, ..MethodSite::default()
        }))
    }

    /// Cache only the resolution of the property. Its value is recomputed
    /// from the live backing store.
    #[cfg(all(feature = "aot-buffer", target_pointer_width = "64"))]
    pub(super) fn t_view_length_site(&self, on: &Value, name: &Value) -> Option<MethodSite> {
        let (_, record) = self.t_view_site(on, name, |word| word == Intrinsic::Length as u32 | abi::PROPERTY)?;
        Some(MethodSite { slot: abi::LENGTH_SLOT, ..record })
    }

    /// The library method `name` of a live view without fields of its own, kept for call site `site`.
    #[cfg(all(feature = "aot-buffer", target_pointer_width = "64"))]
    fn t_view_method_site(&self, site: usize, on: &Value, name: &Value) -> Option<Value> {
        let (id, record) = self.t_view_site(on, name, |word| Intrinsic::from_id(word).is_some())?;
        let method = Value::native_method(id);
        self.install_method(site, MethodSite { function: method.clone(), passes: 1, ..record });
        Some(method)
    }

    /// Keep what a method call on the class `on` itself read, `found`, when that is the plain
    /// field the class or a base holds and no role or member takes the read over.
    pub(super) fn keep_class_method(&self, site: usize, on: &Value, name: &Value, found: &Value) {
        if on.table_kind() != Some(abi::CLASS) || self.t_guard(on, abi::CLASS) & (GUARD_READ | GUARD_MEMBERS) != 0 { return; }
        let Ok(hash) = self.hash(name) else { return };
        if !matches!(self.t_walk(on, |c| Ok(self.t_own_prop(c, name, hash))), Ok(Some(Prop::Plain(v))) if v.same(found)) { return; }
        self.keep_method(site, on, found, false, name, |l, names| {
            watch_table(&l.t_holder(on, abi::CLASS), names);
            l.t_watch_classes(on, names)
        });
    }

    /// Keep `function` as what site `site` finds under `name` for receivers like `on`, after `watch` marked the
    /// tables the lookup read as asked for the names it gets. A receiver whose shape names its fields stands for all of that shape
    /// and prototype, a class for itself alone; nothing is kept for other receivers.
    pub(super) fn keep_method(&self, site: usize, on: &Value, function: &Value, passes: bool, name: &Value, watch: impl FnOnce(&Self, table::Names) -> bool) {
        self.keep_record(site, on, function, passes, 0, name, watch);
    }

    /// [`Context::keep_method`], with the record's `slot`.
    #[allow(clippy::too_many_arguments)]
    fn keep_record(&self, site: usize, on: &Value, function: &Value, passes: bool, slot: u32, name: &Value, watch: impl FnOnce(&Self, table::Names) -> bool) {
        let Ok(hash) = self.hash(name) else { return };
        let names = Some(&[hash, self.hook_name(Hook::GetMissing)][..]);
        let Some((shape, key, _)) = on.read_table(|t| site_key(t, on)).flatten() else { return };
        let proto = if shape == 0 { on.clone() } else { on.read_table(|t| t.proto.clone()).unwrap_or(Value::NIL) };
        if shape == 0 { watch_table(on, names); }
        if !watch(self, names) { return; }
        let changes = table::changes();
        if changes == u32::MAX { return; }
        self.install_method(site, MethodSite { shape, key, function: function.clone(), changes, passes: u32::from(passes), proto, slot, ..MethodSite::default() });
    }

    pub(super) fn install_method(&self, site: usize, record: MethodSite) {
        let state = self.state();
        let mut sites = state.methods.borrow_mut();
        if sites.len() <= site {
            let more = site + 1 - sites.len();
            if sites.try_reserve(more).is_err() { return; }
            sites.resize_with(site + 1, MethodSite::default);
        }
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
            Prop::Getset(_) | Prop::Locked(..) => None,
        }
    }

    /// Mark the classes of `on` as asked for `names`, so that changes of those count.
    pub(super) fn t_watch_classes(&self, on: &Value, names: table::Names) -> bool {
        let Ok(chain) = self.t_chain(on) else { return false };
        for c in chain.iter().skip(1) { watch_table(c, names); }
        true
    }

    /// The hash of the name of `hook`, of which any will do for one without a name.
    pub(in crate::managed::dynamic) fn hook_name(&self, hook: Hook) -> u64 {
        let index = self.state().module.hooks.get(hook as usize).copied().filter(|&i| i != abi::NONE);
        index.and_then(|i| self.hash(self.constant(i)).ok()).unwrap_or(0)
    }

    /// Mark the tables that constructing `object` as an instance of `class` read: the class, its
    /// ancestors and those of the object. False when one of them has no chain.
    pub(in crate::managed::dynamic) fn t_watch_construction(&self, class: &Value, object: &Value) -> bool {
        let own = self.rules().has(Rules::PROTOTYPE_FIELD).then(|| self.prototype_name().and_then(|name| self.hash(&name)));
        let Ok(own) = own.unwrap_or(Ok(0)) else { return false };
        // A function asks its own fields for the prototype alone.
        if let Some(fields) = class.with_function(|f| f.fields.clone()) {
            watch_table(&fields, Some(&[own]));
            return fields.table_kind().is_some();
        }
        let names = Some(&[self.hook_name(Hook::Construct), self.hook_name(Hook::Initialize), own][..]);
        self.t_watch_call(class, names) && self.t_watch_classes(object, names)
    }

    /// A callable can acquire an own call hook or inherit a new one.
    pub(in crate::managed::dynamic) fn t_watch_call(&self, on: &Value, names: table::Names) -> bool {
        watch_table(on, names);
        self.t_watch_classes(on, names)
    }

    /// Mark the tables a lookup through `hops` prototypes from `on` read, so their changes count.
    fn t_watch_lookup(&self, on: &Value, hops: usize, names: table::Names) -> bool {
        let mut cur = on.clone();
        for hop in 0..=hops {
            let Ok(chain) = self.t_chain(&cur) else { return false };
            for (i, t) in chain.iter().enumerate() {
                if i > 0 || hop > 0 { watch_table(t, names); }
            }
            if hop == hops { break; }
            let Some(next) = self.hook(&cur, Hook::GetMissing) else { return false };
            cur = next;
        }
        true
    }

    /// [`Context::t_read_hinted`], with the shape and slot that every table of that shape holds the
    /// field in, when it is an own field in a slot.
    fn t_read_hops(&self, on: &Value, name: &Value, allow_absent: bool) -> Option<(Value, Option<(u64, u32)>, usize)> {
        let (_, hint) = self.name_hint(name)?;
        let rules = self.rules();
        // Hooks live on the prototypes only, and no kind takes a field through its roles.
        let chains = !rules.has(Rules::FIELD_ROLES) && !rules.has(Rules::PROTOTYPE_FIELD);
        let roles = rules.has(Rules::FIELD_ROLES);
        // Through roles, an object's own field still answers first when its holder takes over no
        // reads and has no members. That can change with the holder, so no site keeps it.
        let open = roles && on.table_kind() == Some(abi::OBJECT)
            && self.t_guard(on, abi::OBJECT) & (GUARD_READ | GUARD_MEMBERS) == 0;
        // The caller already keeps the receiver alive. Only a prototype
        // reached after a miss needs another owner for the next iteration.
        let mut inherited = None;
        for hop in 0..MAX_HOPS {
            let cur = inherited.as_ref().unwrap_or(on);
            let me = cur.handle()?;
            let read = |t: Properties<'_>| {
                let kind = t.field_kind().ok_or(())?;
                let through = roles && fielded(kind);
                if through && !(open && hop == 0) || !owns(rules, kind, Space::Field, name) { return Err(()); }
                if let Some((v, at)) = self.t_hint_in(t, me, name, hint)? {
                    let site = if hop == 0 && !through { t.shape_at(at).map(|shape| (shape, at as u32)) } else { None };
                    return if v.tag() == abi::HOLE { Err(()) } else { Ok(Some((v.clone(), site, hop as usize))) };
                }
                if allow_absent && hop == 0 && self.t_plain_name_miss(t, name, hint) {
                    return Ok(Some((Value::NIL, None, 0)));
                }
                if !chains || fielded(kind) { return Err(()); }
                Ok(None)
            };
            // Lists have no own slots but can still inherit a field.
            // Compact objects expose their slots without a temporary table.
            let own = cur.read_properties(&read).or_else(|| cur.read_table(|t| read(Properties::Table(t))))?.ok()?;
            if own.is_some() { return own; }
            if self.t_method_word(cur, name).ok()?.is_some() { return None; }
            let next = self.hook(cur, Hook::GetMissing)?;
            if next.table_kind().is_none() || self.is_callable(&next) { return None; }
            inherited = Some(next);
        }
        None
    }

    /// The value of the plain field that `on` itself has under the constant `name`, and the shape and slot it is in
    /// where that says it for all objects of the shape.
    pub(super) fn t_own_slot(&self, on: &Value, name: &Value) -> Option<(Value, Option<(u64, u32)>)> {
        let ((_, hint), me, rules) = (self.name_hint(name)?, on.handle()?, self.rules());
        on.read_properties(|t| {
            if !owns(rules, t.field_kind()?, Space::Field, name) { return None; }
            let (v, at) = self.t_hint_in(t, me, name, hint).ok()??;
            (v.tag() != abi::HOLE).then(|| (v.clone(), t.shape_at(at).map(|shape| (shape, at as u32))))
        })?
    }

    /// Replace the value of the field `name` in its slot of the shape `on` has, where compiled code may
    /// replace one itself: nothing else about the table changes then, so nothing is told. Gives the value back
    /// otherwise. On a replaced value, gives the shape and the slot.
    pub(super) fn t_store_slot(&self, on: &Value, name: &Value, value: Value) -> Result<(u64, u32), Value> {
        let Some((_, hint)) = self.name_hint(name) else { return Err(value) };
        let rules = self.rules();
        if rules.has(Rules::FIELD_ROLES) || value.tag() == abi::HOLE || value.is_nil() && rules.has(Rules::NIL_REMOVES) { return Err(value); }
        let mut value = Some(value);
        let done = on.edit_table(|t| {
            if t.direct.writes == 0 || !matches!(t.kind, abi::OBJECT | abi::MAP) || !owns(rules, t.kind, Space::Field, name) { return None; }
            let names = &t.fixed.as_ref()?.shape.names;
            let hinted = hint.field.get() as usize;
            let at = if names.get(hinted).is_some_and(|n| n.same(name)) { hinted } else { names.iter().position(|n| n.same(name))? };
            match t.replace_at(at, name, value.take()?) {
                Ok(old) => {
                    hint.field.set(at as u32);
                    Some((old, (t.direct.shape, at as u32)))
                }
                Err(v) => { value = Some(v); None }
            }
        }).flatten();
        match (done, value) {
            // The old value goes outside the borrow.
            (Some((old, site)), _) => { drop(old); Ok(site) }
            (None, v) => Err(v.unwrap_or(Value::NIL)),
        }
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
        let open = roles && on.table_kind() == Some(abi::OBJECT)
            && self.t_guard(on, abi::OBJECT) & (GUARD_WRITE | GUARD_MEMBERS) == 0;
        // The first field of a table that grows its fields from a root shape takes one more slot of it.
        let root = on.read_table(|t| (t.fixed.is_none() && t.map.is_empty()).then(|| self.t_root(t.kind)).flatten()).flatten();
        let mut spare = root.filter(|_| adds).and_then(|root| on.first_fields(root));
        let mut value = Some(value);
        let mut site = None;
        let done = on.with_entry(|| Some(hint.hash), |t| {
            let through = roles && fielded(t.kind);
            let direct = !t.separate && !t.frozen() && !matches!(t.kind, abi::TUPLE | abi::CLASS | abi::VALUE | abi::LIST)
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

    /// Add the field `name` to the object `on` in one step, where an add of that name went from the
    /// shape `on` has, [`Context::t_add_known`] found one to an object of the same prototype plain,
    /// and nothing that add read changed since. The shape it led to holds the name, so
    /// the one `on` has does not. Gives the value back otherwise. The store `site` learns the step.
    pub(super) fn t_add_step(&self, on: &Value, name: &Value, mut value: Value, site: Option<usize>) -> Result<(), Value> {
        let Some((index, hint)) = self.name_hint(name) else { return Err(value) };
        let changes = table::changes();
        if changes == u32::MAX || value.tag() == abi::HOLE { return Err(value); }
        if value.is_nil() && self.rules().has(Rules::NIL_REMOVES) { return Err(value); }
        let (steps, adds) = (hint.steps.borrow(), hint.adds.borrow());
        if steps.is_empty() || adds.is_empty() { return Err(value); }
        let (steps, adds) = (&steps[..], &adds[..]);
        if let Some((shape, proto)) = bare::seen(on).map(|(shape, proto, _)| (shape, proto)) {
            let step = steps.iter().position(|s| s.0 == shape);
            let known = adds.iter().position(|(of, closed, at)| !closed && *at == changes && proto_key(of) == proto);
            let (Some(step), Some(known)) = (step, known) else { return Err(value) };
            let (before, after) = &steps[step];
            match bare::append(on, after, value) {
                Ok(slot) => {
                    hint.field.set(slot as u32);
                    if let Some(site) = site { self.keep_add(site, index, *before, after, &adds[known].0, changes); }
                    return Ok(());
                }
                Err(v) => value = v,
            }
        }
        let root = self.t_root(abi::OBJECT);
        // The table may start growing its fields with this one.
        let mut first = root.filter(|root| steps.iter().any(|s| s.0 == Rc::as_ptr(root) as usize as u64)).and_then(|root| on.first_fields(root));
        let mut value = Some(value);
        let mut enlarged = None;
        let slot = on.add_to_table(Some(hint.hash), |t| {
            let plain = t.kind == abi::OBJECT && t.flags & (CLOSED | READONLY | SEALED | BOXED) == 0 && t.map.is_empty()
                && t.hidden.is_empty() && t.weak == 0 && t.keys.is_nil() && !(t.proto.is_nil() && !t.linear.is_empty());
            if !plain { return None; }
            let from = match &t.fixed {
                Some(f) => f.shape.address(),
                None => Rc::as_ptr(root?) as usize as u64,
            };
            let step = steps.iter().position(|s| s.0 == from)?;
            let known = adds.iter().position(|(proto, closed, at)| {
                !closed && *at == changes && proto.tag() == t.proto.tag() && proto.handle() == t.proto.handle()
            })?;
            if t.fixed.is_none() { t.fixed = Some(first.take()?); }
            let f = t.fixed.as_mut()?;
            let room = f.slots.capacity();
            match f.append(&steps[step].1, value.take()?) {
                Ok(at) => {
                    if f.slots.capacity() != room { enlarged = Some(f.slots.capacity()); }
                    Some((at, step, known))
                }
                Err(v) => { value = Some(v); None }
            }
        });
        let Some((slot, step, known)) = slot else { return Err(value.unwrap_or(Value::NIL)) };
        let ((before, after), proto) = (&steps[step], &adds[known].0);
        hint.field.set(slot as u32);
        if let Some(room) = enlarged { self.note_room(proto, room); }
        if let Some(site) = site { self.keep_add(site, index, *before, after, proto, changes); }
        Ok(())
    }

    /// Have the next instances that inherit from `proto` be born with room for `room` fields.
    fn note_room(&self, proto: &Value, room: usize) {
        let made = self.state().made.borrow();
        let Some(m) = made.iter().find(|m| m.proto.same(proto)) else { return };
        let room = room.min(MAX_GROWN) as u32;
        if room <= m.room.get() { return; }
        m.room.set(room);
        self.state().births.borrow_mut().forget(proto);
        self.state().literals.borrow_mut().forget(proto);
    }

    /// For how many fields the instances that inherit from `proto` needed room so far, where that is known.
    pub(super) fn t_noted_room(&self, proto: &Value) -> usize {
        self.state().made.borrow().iter().find(|m| m.proto.same(proto)).map_or(0, |m| m.room.get() as usize)
    }

    /// Let compiled code at the store `site` repeat an add that led objects with the prototype
    /// `proto` from the shape `before` to `after`, while the count of changes is `changes`. A site
    /// that replaces the field in objects that have it keeps that. Steps that the site has no place for are kept by
    /// shape and `name`, a constant.
    fn keep_add(&self, site: usize, name: u32, before: u64, after: &Rc<Shape>, proto: &Value, changes: u32) {
        let slots = after.names.len() as u32;
        if cfg!(not(target_pointer_width = "64")) || before == 0 || slots == 0 || changes == u32::MAX { return; }
        let key = table::proto_key(proto);
        let known = |s: &MethodSite| {
            if s.slot != 0 { return true; }
            if s.changes != changes || s.shape == 0 || s.function.word().aux == 0 { return false; }
            // A site that adds to objects of several kinds keeps the step it has, but now and then
            // takes another, so that one it never meets again does not stay.
            let turn = self.state().other_adds.get().wrapping_add(1);
            self.state().other_adds.set(turn);
            s.shape == before && s.key == key || turn % 8 != 0
        };
        let kept = self.state().methods.borrow().get(site).is_some_and(known);
        if kept { return self.t_keep_step(name, before, after, proto, changes); }
        let function = Value::plain(Word { tag: abi::NIL, aux: slots, bits: Rc::as_ptr(after) as usize as u64 });
        self.install_method(site, MethodSite { shape: before, key, function, changes, proto: proto.clone(), ..MethodSite::default() });
    }

    /// Add the field `name` to the object `on` with a plain store, where adding that name to an
    /// object of this prototype was found to be one, with nothing that lookup read changed since.
    /// Gives the value back otherwise. The store `site` learns the step along the shapes.
    pub(super) fn t_add_known(&self, on: &Value, name: &Value, value: Value, site: Option<usize>) -> Result<Res<()>, Value> {
        let Some((index, hint)) = self.name_hint(name) else { return Err(value) };
        let Some(me) = on.handle() else { return Err(value) };
        let own = on.read_table(|t| {
            (t.kind == abi::OBJECT && t.flags & (READONLY | BOXED) == 0 && t.find(hint.hash, |k| self.t_same(me, k, name)).is_none())
                .then(|| (t.proto.clone(), t.flags & CLOSED != 0, t.proto.is_nil() && !t.linear.is_empty()))
        });
        let Some((proto, closed, listed)) = own.flatten() else { return Err(value) };
        // Only roles let a closed object take a field: the one its class declares.
        if closed && !self.rules().has(Rules::FIELD_ROLES) { return Err(value); }
        let before = Some(self.t_shape_before(on)).filter(|&at| at != 0);
        let changes = table::changes();
        if changes == u32::MAX { return Err(value); }
        // The count at which the add was found to be plain.
        let mut checked = changes;
        let known = !listed && hint.adds.borrow().iter().any(|seen| {
            seen.0.tag() == proto.tag() && seen.0.handle() == proto.handle() && seen.1 == closed && seen.2 == changes
        });
        if !known {
            let names = [hint.hash, self.hook_name(Hook::SetMissing)];
            if !matches!(self.t_plain_add(on, name), Ok(true)) || !self.t_watch_classes(on, Some(&names))
                || self.rules().has(Rules::PROTOTYPE_FIELD) && !self.t_watch_added(abi::ON_OBJECT, Some(&names)) { return Err(value); }
            checked = table::changes();
            let new = (proto.clone(), closed, checked);
            // An entry of another count holds no more.
            drop(keep_hint(&hint.adds, new, |seen| seen.0.handle() == proto.handle() && seen.1 == closed || seen.2 != changes));
        }
        let mut value = value;
        if !(value.is_nil() && self.rules().has(Rules::NIL_REMOVES)) {
            value = match self.t_grow(on, name, hint.hash, value) {
                Ok(Ok(())) => {
                    if !closed {
                        let after = on.read_table(|t| t.fixed.as_ref().map(|f| f.shape.share())).flatten();
                        if let (Some(before), Some(after)) = (before, after) {
                            if let Some(site) = site { self.keep_add(site, index, before, &after, &proto, checked); }
                            drop(keep_hint(&hint.steps, (before, after), |step| step.0 == before));
                        }
                    }
                    return Ok(Ok(()));
                }
                Ok(Err(v)) => v,
                Err(status) => return Ok(Err(status)),
            };
        }
        Ok(self.t_store(on, abi::OBJECT, name, value))
    }

    /// Store the plain field `name`, a constant, of the object `on`, or add it, where that is known to be no more than
    /// that. Gives the value back otherwise.
    pub(super) fn t_put_known(&self, on: &Value, name: &Value, value: Value) -> Result<Res<()>, Value> {
        let value = match self.t_add_step(on, name, value, None) { Ok(()) => return Ok(Ok(())), Err(value) => value };
        let value = match self.t_store_slot(on, name, value) { Ok(_) => return Ok(Ok(())), Err(value) => value };
        self.t_add_known(on, name, value, None)
    }

    /// The address of the shape that a new field of the object `on` leads on from.
    pub(super) fn t_shape_before(&self, on: &Value) -> u64 {
        on.read_table(|t| match &t.fixed {
            Some(f) => f.shape.address(),
            None => self.t_root(t.kind).map_or(0, |root| Rc::as_ptr(root) as usize as u64),
        }).unwrap_or(0)
    }

    /// Whether adding each of the names of `shape` to the object `on`, which has none, was found to be a plain store.
    pub(super) fn t_adds_plainly(&self, on: &Value, shape: &Shape) -> bool {
        let Some(proto) = on.read_table(|t| (t.count() == 0).then(|| t.proto.clone())).flatten() else { return false };
        let changes = table::changes();
        changes != u32::MAX && shape.names.iter().all(|name| self.name_hint(name).is_some_and(|(_, hint)| {
            hint.adds.borrow().iter().any(|(of, closed, at)| !closed && *at == changes && of.tag() == proto.tag() && of.handle() == proto.handle())
        }))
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

    /// A reflective write reports refusal even when ordinary assignments silently ignore it.
    pub(crate) fn write_refused(&self, on: &Value, key: &Value) -> Res<bool> {
        let Some((kind, flags, inherits)) = on.read_table(|t| (t.kind, t.flags, !t.proto.is_empty())) else { return Ok(false) };
        if flags & READONLY != 0 || kind == abi::TUPLE { return Ok(true); }
        let norm = self.t_normal(kind, key)?;
        if kind == abi::OBJECT && (flags & BOXED != 0 || inherits || self.rules().has(Rules::PROTOTYPE_FIELD)) {
            return Ok(match self.t_raw(on, kind, &norm)? {
                Raw::Text(..) | Raw::Locked(..) => true,
                Raw::Getset(_, set, _) => set.is_nil(),
                Raw::Plain(_) => false,
                Raw::Absent | Raw::Hole => self.t_inherited_setter(on, &norm)?.map_or(flags & CLOSED != 0, |set| set.is_nil()),
            });
        }
        self.t_closed_to(on, kind, &norm)
    }

    /// Give `on` the field `name` of its own, or replace it, whatever it inherits. False when `on` refuses.
    pub(super) fn t_put_own(&self, on: &Value, name: &Value, value: Value) -> Res<bool> {
        if self.hook(on, Hook::SetIndex).is_some() { return self.set_field(on, name, value).map(|()| true); }
        let fields = self.t_function_fields(on)?;
        let own = fields.as_ref().unwrap_or(on);
        let Some((kind, flags)) = own.read_table(|t| (t.kind, t.flags)) else { return Ok(false) };
        if flags & READONLY != 0 || kind == abi::TUPLE { return Ok(false); }
        let norm = self.t_normal(kind, name)?;
        match self.t_raw(own, kind, &norm)? {
            Raw::Text(..) | Raw::Locked(..) | Raw::Getset(..) => Ok(false),
            Raw::Plain(_) => self.set_field(on, name, value).map(|()| true),
            Raw::Absent | Raw::Hole if flags & CLOSED != 0 => Ok(false),
            Raw::Absent | Raw::Hole => self.t_define(on, name, value, true).map(|()| true),
        }
    }

    fn t_closed_to(&self, on: &Value, kind: u32, norm: &Value) -> Res<bool> {
        if !fielded(kind) || kind == abi::CLASS || !self.rules().has(Rules::PROTOTYPE_FIELD) { return Ok(false); }
        if on.read_table(|t| t.flags & CLOSED != 0) != Some(true) { return Ok(false); }
        Ok(!matches!(self.t_raw(on, kind, norm)?, Raw::Plain(_) | Raw::Locked(..) | Raw::Getset(..)))
    }

    pub fn set_field(&self, on: &Value, name: &Value, value: Value) -> Res<()> {
        self.t_assign(on, name.clone(), value, Space::Field, 0)
    }

    pub(super) fn t_assign(&self, on: &Value, key: Value, value: Value, space: Space, depth: u32) -> Res<()> {
        self.t_assign_with(on, key, value, space, depth, false)
    }

    /// The setter that an assignment to an object that takes no new values still runs.
    #[cold]
    fn t_setter_of_closed(&self, on: &Value, kind: u32, name: &Value) -> Res<Option<Value>> {
        if !fielded(kind) || self.rules().has(Rules::FIELD_ROLES) { return Ok(None); }
        match self.t_raw_at(on, kind, name)?.0 {
            Raw::Getset(_, set, _) => Ok(Some(set)),
            Raw::Plain(_) | Raw::Locked(..) | Raw::Text(..) => Ok(None),
            Raw::Hole | Raw::Absent => self.t_inherited_setter(on, name),
        }
    }

    pub(super) fn t_assign_with(&self, on: &Value, key: Value, value: Value, space: Space, depth: u32, bare: bool) -> Res<()> {
        if depth > MAX_HOPS { return self.raise(abi::STACK_LIMIT); }
        let Some((kind, locked)) = self.t_shape(on) else { return self.t_assign_plain(on, key, value) };
        if locked {
            if let Some(set) = self.t_setter_of_closed(on, kind, &key)? { return self.t_call_setter(on, &set, value); }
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
        if matches!(kind, abi::MAP | abi::SET) {
            if let Some(fields) = self.t_collection_fields(on)? {
                let name = self.t_normal(abi::OBJECT, &key)?;
                let set = match self.t_raw(&fields, abi::OBJECT, &name)? {
                    Raw::Getset(_, set, _) => Some(set),
                    Raw::Locked(..) => Some(Value::NIL),
                    Raw::Plain(_) => None,
                    _ => self.t_inherited_setter(on, &name)?,
                };
                if let Some(set) = set { return self.t_call_setter(on, &set, value); }
                return self.t_store(&fields, abi::OBJECT, &name, value);
            }
        }
        let norm = self.t_normal(kind, &key)?;
        self.t_valid_key(&norm)?;
        if kind == abi::LIST && norm.is_text() && rules.has(Rules::SPARSE_LISTS) && rules.has(Rules::FIELDS_ARE_KEYS) {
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
            if let Some(set) = self.t_setter_of_closed(on, kind, &norm)? { return self.t_call_setter(on, &set, value); }
            return if rules.has(Rules::IGNORED_WRITES) { Ok(()) } else { self.raise(abi::TYPE) };
        }
        match self.t_raw_at(on, kind, &norm)? {
            (Raw::Text(..) | Raw::Locked(..), _) => return if rules.has(Rules::IGNORED_WRITES) { Ok(()) } else { self.raise(abi::TYPE) },
            (Raw::Getset(_, set, _), _) => return self.t_call_setter(on, &set, value),
            (Raw::Plain(old), at) => {
                let mut value = kept_kind(rules, kind, &old, value);
                drop(old);
                let plain = !(kind == abi::CLASS && rules.has(Rules::FIELD_ROLES)) && !(rules.has(Rules::NIL_REMOVES) && value.is_nil());
                if let Some(at) = at.filter(|_| plain) {
                    match on.with_entry(|| norm.is_text().then(|| self.hash(&norm).ok()).flatten(), |t| t.replace_at(at, &norm, value)) {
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
        if is_fielded || kind == abi::LIST && norm.is_text() && rules.has(Rules::PROTOTYPE_FIELD) {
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
        let given = self.to_num(value)?;
        let n = given as usize;
        if n as f64 != given || n as u64 > u64::from(u32::MAX) {
            return self.raise_with(abi::BOUNDS, abi::MSG_OVERSIZE, vec![alloc::string::String::from("array length")]);
        }
        if text_positions(abi::LIST, self.rules())
            && on.read_table(|t| n < t.items.len() && !t.map.is_empty()) == Some(true) {
            let keys = on.read_table(|t| {
                let mut out = Vec::new();
                for k in t.every_key() { self.push(&mut out, k.clone())?; }
                Res::Ok(out)
            }).unwrap()?;
            for k in keys {
                if self.t_position_spelling(&k)?.is_some_and(|pos| pos as usize >= n) {
                    self.t_remove_own(on, &k)?;
                }
            }
        }
        let grown = on.with_table(|t| {
            if n <= t.items.len() { t.items.truncate(n); return true; }
            if t.items.try_reserve(n - t.items.len()).is_err() { return false; }
            t.items.resize(n, Value::HOLE);
            true
        });
        if grown == Some(true) { Ok(()) } else { self.oversized("array length") }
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
            if !matches!(self.t_raw(on, kind, key)?, Raw::Plain(_) | Raw::Locked(..) | Raw::Getset(..)) && !own(self)? {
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
            if info.text_indices(self.rules()) { return self.t_view_write(on, info, &key, value); }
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
        #[cfg(feature = "aot-fiber")]
        if let Some(own) = self.fiber_fields(on)? {
            return self.t_assign_apart(on, &own, &key, value);
        }
        let Some(fields) = self.t_function_fields(on)? else { return {
            if on.tag() > abi::HOLE && self.rules().has(Rules::IGNORED_WRITES) { return Ok(()); }
            let shown = self.display_plain(&key, false).unwrap_or_default();
            self.raise_with(abi::TYPE, abi::MSG_STORE, vec![self.kind_name(on), shown])
        } };
        self.t_assign_apart(on, &fields, &key, value)
    }

    /// Assign to `on`, whose fields are in the table `own`: a setter gets `on` itself.
    fn t_assign_apart(&self, on: &Value, own: &Value, key: &Value, value: Value) -> Res<()> {
        let name = self.t_normal(abi::OBJECT, key)?;
        let set = match self.t_raw(own, abi::OBJECT, &name)? {
            Raw::Getset(_, set, _) => Some(set),
            Raw::Hole | Raw::Absent => self.t_setter_behind(on, own, &name)?,
            Raw::Plain(_) | Raw::Locked(..) | Raw::Text(..) => None,
        };
        match set {
            Some(set) => self.t_call_setter(on, &set, value),
            None => self.set_field(own, key, value),
        }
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
        let norm = self.t_position_name(on, kind, &norm)?.unwrap_or(norm);
        let lay = layout(kind, rules);
        if lay != Layout::Hashed {
            if let Some(i) = self.t_item_key(on, kind, rules, &norm)? {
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
            Prop::Plain(v) | Prop::Locked(_, v) => v,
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
        let entry = on.with_entry(|| norm.is_text().then_some(hash), |t| t.take(hash, |k| self.t_same(me, k, &norm))).flatten();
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

    pub(in crate::managed::dynamic) fn remove_property(&self, on: &Value, key: &Value) -> Res<bool> {
        let fields = on.collection_fields();
        if fields.as_ref().is_some_and(Value::is_nil) { return Ok(false); }
        Ok(self.remove(fields.as_ref().unwrap_or(on), key)?.is_some())
    }

    /// Delete can report either success or whether the key existed.
    pub(super) fn t_delete(&self, on: &Value, key: &Value) -> Res<bool> {
        self.t_delete_with(on, key, !self.rules().has(Rules::IGNORED_WRITES))
    }

    pub(in crate::managed::dynamic) fn t_delete_with(&self, on: &Value, key: &Value, strict: bool) -> Res<bool> {
        let refused = || if strict { self.raise(abi::TYPE) } else { Ok(false) };
        #[cfg(feature = "aot-buffer")]
        if let Some(mut info) = self.typed_info(on).filter(|v| v.text_indices(self.rules())) {
            match self.t_view_key(on, &mut info, key)? {
                ViewKey::Number(index) if index.is_some_and(|i| i < self.typed_count(&info)) => return refused(),
                ViewKey::Number(_) => {}
                ViewKey::Name(name) => {
                    if let Some(fields) = self.typed_fields(on) {
                        if self.rules().has(Rules::DELETE_RESULT) { return self.t_delete_with(&fields, &name, strict); }
                        self.remove(&fields, &name)?;
                    }
                }
            }
            return Ok(true);
        }
        if self.rules().has(Rules::PROTOTYPE_FIELD) {
            if let Some(h) = self.hook(on, Hook::DeleteIndex) {
                let done = self.call_value(&h, vec![on.clone(), key.clone()])?;
                return self.truthy(&done);
            }
        }
        if self.rules().has(Rules::DELETE_RESULT) {
            let name = self.t_number_name(on, key);
            if self.t_remove_text_field(on, name.as_ref().unwrap_or(key)) { return Ok(true); }
            if on.table_kind() == Some(abi::LIST) || on.is_text() {
                if super::super::library::implied_key(self, on, key)? { return refused(); }
                if on.is_text() { return Ok(true); }
            }
            // Check the descriptor without calling a getter. Sealing an object
            // cannot make deleting an absent or inherited property fail.
            let function = on.with_function(|f| f.fields.clone());
            if function.is_some() && self.t_has_prototype(on) && self.text_of(key).is_some_and(|t| t.bytes() == b"prototype") { return refused(); }
            let fields = function.or_else(|| on.collection_fields());
            let target = fields.as_ref().unwrap_or(on);
            if target.is_nil() && fields.is_some() { return Ok(true); }
            let Some((kind, locked)) = self.t_shape(target) else { return self.raise(abi::TYPE) };
            let name = self.t_normal(kind, key)?;
            match self.t_raw(target, kind, &name)? {
                Raw::Absent | Raw::Hole => return Ok(true),
                Raw::Getset(_, _, false) | Raw::Locked(false, _) | Raw::Text(..) => return refused(),
                _ if locked || target.read_table(|t| t.flags & SEALED != 0) == Some(true) => return refused(),
                _ => {}
            }
            self.remove(target, &name)?;
            return Ok(true);
        }
        let existed = self.remove_property(on, key)?;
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
            if info.text_indices(rules) {
                return Ok(self.t_view_read(on, info, key, Some(Want::PRESENT))?.is_some());
            }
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

#[cfg(test)]
mod index_tests {
    use super::*;
    use crate::managed::dynamic::image::tests::{with_module, with_names};

    fn property_rules() -> Rules {
        Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::TEXT_KEYS).with(Rules::FIELDS_ARE_KEYS).with(Rules::SPARSE_LISTS)
            .with(Rules::NUMERIC_KEYS_UNIFY).with(Rules::PROTOTYPE_FIELD)
    }

    #[test]
    fn stored_elements_follow_index_policy_and_skip_holes() {
        for (policy, key) in [(crate::aot_abi::ZERO_BASED, 1), (ONE_BASED, 2), (FROM_END, -1)] {
            let rules = Rules::new(policy, crate::aot_abi::UTF16, abi::NumberFormat::Shortest);
            with_names(rules, &[], |ctx| {
                for kind in [abi::LIST, abi::TUPLE] {
                    let list = ctx.new_list(kind, vec![Value::HOLE, Value::int(42)]).unwrap();
                    assert_eq!(ctx.t_item(&list, &Value::int(key)).unwrap().as_index(), Some(42));
                    assert!(ctx.t_item(&list, &Value::int(key - 1)).is_none());
                    assert!(ctx.t_item(&list, &Value::num(0.5)).is_none());
                    assert!(ctx.t_item(&list, &Value::int(9)).is_none());
                }
            });
        }
    }

    #[test]
    fn a_frozen_inherited_field_blocks_additions_until_shadowed() {
        for strict in [false, true] {
            let rules = property_rules();
            with_names(if strict { rules } else { rules.with(Rules::IGNORED_WRITES) }, &["key"], |ctx| {
                let new = || ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                let (base, middle, leaf) = (new(), new(), new());
                ctx.t_set_prototype(&leaf, middle.clone()).unwrap();
                ctx.t_set_prototype(&middle, base.clone()).unwrap();
                let key = ctx.constant(0);
                ctx.raw_set(&base, key.clone(), Value::num(1.0)).unwrap();
                assert!(ctx.t_plain_add(&leaf, key).unwrap());
                ctx.intrinsic(Intrinsic::Freeze, vec![base]).unwrap();
                assert!(!ctx.t_plain_add(&leaf, key).unwrap());
                assert!(ctx.write_refused(&leaf, key).unwrap());
                let write = ctx.set_field(&leaf, key, Value::num(2.0));
                assert_eq!(write.is_err(), strict);
                assert!(!ctx.has_own(&leaf, key).unwrap());
                if strict { return; }
                ctx.raw_set(&middle, key.clone(), Value::num(3.0)).unwrap();
                assert!(!ctx.write_refused(&leaf, key).unwrap());
                ctx.set_field(&leaf, key, Value::num(4.0)).unwrap();
                assert!(ctx.has_own(&leaf, key).unwrap());
            });
        }
    }

    #[test]
    fn deletion_on_a_frozen_object_distinguishes_an_own_key_from_a_missing_one() {
        let rules = property_rules().with(Rules::DELETE_RESULT);
        for strict in [false, true] {
            with_names(if strict { rules } else { rules.with(Rules::IGNORED_WRITES) }, &["key", "absent"], |ctx| {
                let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                let key = ctx.constant(0);
                ctx.raw_set(&on, key.clone(), Value::num(1.0)).unwrap();
                ctx.intrinsic(Intrinsic::Freeze, vec![on.clone()]).unwrap();
                assert!(ctx.t_delete(&on, ctx.constant(1)).unwrap());
                let deleted = ctx.t_delete(&on, key);
                if strict { assert!(deleted.is_err()); } else { assert!(!deleted.unwrap()); }
                assert!(ctx.has_own(&on, key).unwrap());
            });
        }
    }

    #[test]
    fn a_fixed_accessor_refuses_deletion_and_replacement_without_calling_the_getter() {
        let rules = property_rules().with(Rules::DELETE_RESULT).with(Rules::IGNORED_WRITES);
        with_names(rules, &["field", "get", "configurable", "value"], |ctx| {
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let key = ctx.constant(0);
            let descriptor = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let get = Value::plain(Word::native(Intrinsic::Throw as u32));
            ctx.raw_set(&descriptor, ctx.constant(1).clone(), get.clone()).unwrap();
            ctx.raw_set(&descriptor, ctx.constant(2).clone(), Value::bool(false)).unwrap();
            ctx.t_define_property(&on, key, &descriptor).unwrap();
            assert!(!ctx.t_delete(&on, key).unwrap());
            ctx.remove(&descriptor, ctx.constant(1)).unwrap();
            ctx.raw_set(&descriptor, ctx.constant(3).clone(), Value::int(2)).unwrap();
            assert!(ctx.t_define_property(&on, key, &descriptor).is_err());
            let entry = ctx.t_own_entry(&on, key).unwrap().unwrap();
            assert!(entry[1].same(&get));
            assert_eq!(entry[3].as_bool(), Some(false));
        });
    }

    #[test]
    fn a_read_only_descriptor_removes_the_writable_slot_and_preserves_its_value() {
        with_names(property_rules().with(Rules::DELETE_RESULT), &["x", "writable", "configurable", "value"], |ctx| {
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let key = ctx.constant(0);
            let held = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.set_field(&on, key, held.clone()).unwrap();
            let descriptor = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.raw_set(&descriptor, ctx.constant(1).clone(), Value::bool(false)).unwrap();
            ctx.t_define_property(&on, key, &descriptor).unwrap();
            assert!(ctx.set_field(&on, key, Value::int(2)).is_err());
            assert!(ctx.get(&on, key).unwrap().same(&held));
            let entry = ctx.t_own_entry(&on, key).unwrap().unwrap();
            assert_eq!(entry[2].as_bool(), Some(false));
            assert_eq!(entry[3].as_bool(), Some(true));
            ctx.raw_set(&descriptor, ctx.constant(1).clone(), Value::bool(true)).unwrap();
            ctx.t_define_property(&on, key, &descriptor).unwrap();
            assert!(ctx.get(&on, key).unwrap().same(&held));
            ctx.set_field(&on, key, Value::num(-0.0)).unwrap();
            ctx.raw_set(&descriptor, ctx.constant(1).clone(), Value::bool(false)).unwrap();
            ctx.raw_set(&descriptor, ctx.constant(2).clone(), Value::bool(false)).unwrap();
            ctx.t_define_property(&on, key, &descriptor).unwrap();
            assert!(ctx.t_delete(&on, key).is_err());
            ctx.raw_set(&descriptor, ctx.constant(3).clone(), Value::num(0.0)).unwrap();
            assert!(ctx.t_define_property(&on, key, &descriptor).is_err());
            ctx.raw_set(&descriptor, ctx.constant(3).clone(), Value::num(-0.0)).unwrap();
            ctx.t_define_property(&on, key, &descriptor).unwrap();
        });
    }

    #[test]
    fn data_descriptor_replaces_both_accessors_and_preserves_enumeration() {
        with_names(property_rules(), &["amount", "value", "enumerable", "writable"], |ctx| {
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let descriptor = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let key = ctx.constant(0);
            let fail = Value::plain(Word::native(Intrinsic::Throw as u32));
            ctx.t_accessors(&on, key, Some(fail.clone()), Some(fail)).unwrap();
            ctx.raw_set(&descriptor, ctx.constant(1).clone(), Value::num(4.0)).unwrap();
            ctx.t_define_property(&on, key, &descriptor).unwrap();
            assert_eq!(ctx.get(&on, key).unwrap().as_num(), Some(4.0));
            assert_eq!(on.read_table(|t| t.first_keys().count()), Some(1));
            ctx.raw_set(&descriptor, ctx.constant(2).clone(), Value::bool(false)).unwrap();
            ctx.t_define_property(&on, key, &descriptor).unwrap();
            assert_eq!(on.read_table(|t| t.first_keys().count()), Some(0));
            ctx.remove(&descriptor, ctx.constant(1)).unwrap();
            ctx.raw_set(&descriptor, ctx.constant(3).clone(), Value::bool(true)).unwrap();
            ctx.t_define_property(&on, key, &descriptor).unwrap();
            assert_eq!(ctx.get(&on, key).unwrap().as_num(), Some(4.0));
        });
    }

    #[test]
    fn named_indices_recheck_each_layout_and_exclude_boxed_receivers() {
        with_names(property_rules(), &["ore", "supplyTotal"], |ctx| {
            let (a, b) = (ctx.constant(0), ctx.constant(1));
            let x = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let y = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            for (record, left, right, value) in [(&x, a, b, 5), (&y, b, a, 17)] {
                ctx.raw_set(record, left.clone(), Value::int(value)).unwrap();
                ctx.raw_set(record, right.clone(), Value::int(value + 1)).unwrap();
            }
            for _ in 0..3 {
                for (record, name, expected) in [(&x, a, 5), (&y, a, 18), (&x, b, 6), (&y, b, 17)] {
                    let via_key = ctx.t_named_entry(record, name, 0).unwrap();
                    assert_eq!(via_key.as_index(), Some(expected));
                    assert_eq!(via_key.word(), ctx.get(record, name).unwrap().word());
                }
            }
            ctx.remove(&x, a).unwrap();
            assert!(ctx.t_named_entry(&x, a, 0).is_none());
            y.with_table(|t| t.flags |= BOXED).unwrap();
            assert!(ctx.t_named_entry(&y, a, 0).is_none());
        });
        with_names(Rules::default(), &["ore"], |ctx| {
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let name = ctx.constant(0);
            ctx.raw_set(&on, name.clone(), Value::int(9)).unwrap();
            assert!(ctx.t_named_entry(&on, name, 0).is_none());
        });
    }

    #[test]
    fn named_probes_borrow_values_and_distinguish_misses_from_undefined() {
        with_names(property_rules(), &["entry", "absent"], |ctx| {
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let (entry, absent) = (ctx.constant(0), ctx.constant(1));
            let probe = |k: &Value| {
                // SAFETY: the inputs stay alive. Copy the result before
                // mutating the object or calling back into the runtime.
                unsafe { crate::managed::dynamic::lumen_v1_lookup_name(ctx, &on.0, &k.0).as_ref().copied() }
            };
            ctx.raw_set(&ctx.state().globals, ctx.new_text("\0builtin9").unwrap(), proto.clone()).unwrap();
            let value = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.raw_set(&on, entry.clone(), value.clone()).unwrap();
            let before = value.payload().unwrap().strong();
            assert_eq!(probe(entry), Some(value.word()));
            assert_eq!(value.payload().unwrap().strong(), before);
            assert!(ctx.t_find(&on, absent, Want::FIELD, 0).unwrap().is_none());
            assert_eq!(probe(absent), Some(Word::NIL));
            ctx.raw_set(&proto, absent.clone(), Value::int(9)).unwrap();
            assert_eq!(probe(absent), None);
            ctx.t_accessor(&on, entry, Value::plain(Word::native(Intrinsic::Throw as u32)), false).unwrap();
            assert_eq!(probe(entry), None);
            assert_eq!(probe(&Value::int(3)), None);
            ctx.t_define(&on, entry, Value::num(4.0), true).unwrap();
            assert_eq!(probe(entry), Some(Word::num(4.0)));
        });
    }

    #[test]
    fn identity_lookups_borrow_only_the_current_plain_entry() {
        with_names(property_rules(), &[], |ctx| {
            let mut table = Table::new(abi::MAP);
            table.weak = WEAK_KEYS;
            let map = ctx.new_table(table).unwrap();
            let key = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let other = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let probe = |on: &Value, k: &Value| {
                // SAFETY: the inputs stay alive and the result is copied
                // immediately, before any changes to the runtime or map.
                unsafe {
                    crate::managed::dynamic::lumen_v1_lookup_identity(ctx, &on.0, &k.0).as_ref().copied()
                }
            };
            assert_eq!(probe(&map, &key), None);
            ctx.set(&map, key.clone(), Value::int(31)).unwrap();
            assert_eq!(probe(&map, &key), Some(Word::int(31)));
            assert_eq!(probe(&key, &key), None);
            assert_eq!(probe(&map, &other), None);
            ctx.set(&map, key.clone(), other.clone()).unwrap();
            assert_eq!(probe(&map, &key), Some(other.word()));
            ctx.remove(&map, &key).unwrap();
            assert_eq!(probe(&map, &key), None);
        });
    }

    #[test]
    fn raw_object_entries_recheck_identity_presence_and_current_owners() {
        with_names(property_rules(), &[], |ctx| {
            for weak in [0, WEAK_KEYS, WEAK_VALUES, WEAK_KEYS | WEAK_VALUES] {
                let mut table = Table::new(abi::MAP);
                table.weak = weak;
                let map = ctx.new_table(table).unwrap();
                let key = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                let other = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                let record = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                ctx.set(&map, key.clone(), record.clone()).unwrap();
                assert!(ctx.t_object_entry(&map, &other).is_none());
                let first = ctx.t_object_entry(&map, &key).unwrap();
                assert!(first.same(&record));
                ctx.set(&map, key.clone(), Value::int(31)).unwrap();
                assert_eq!(ctx.raw_get(&map, &key).unwrap().unwrap().word(), Word::int(31));
                ctx.remove(&map, &key).unwrap();
                assert!(ctx.t_object_entry(&map, &key).is_none());
                assert!(ctx.raw_get(&map, &key).unwrap().is_none());
                ctx.set(&map, other.clone(), Value::int(13)).unwrap();
                assert!(ctx.t_object_entry(&map, &key).is_none());
                assert!(first.same(&record));
                assert_eq!(ctx.t_object_entry(&map, &other).unwrap().word(), Word::int(13));
            }
        });
    }

    #[test]
    fn raw_object_entries_exclude_custom_hashes_nonmaps_and_structural_keys() {
        with_names(property_rules().with(Rules::STRUCTURAL_KEYS), &[], |ctx| {
            let map = ctx.new_table(Table::new(abi::MAP)).unwrap();
            let key = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let list = ctx.new_list(abi::LIST, vec![Value::int(12)]).unwrap();
            ctx.set(&map, list.clone(), Value::int(11)).unwrap();
            assert!(ctx.t_object_entry(&map, &list).is_none());
            assert!(ctx.t_object_entry(&list, &key).is_none());
            ctx.set(&map, key.clone(), Value::int(19)).unwrap();
            assert!(ctx.t_object_entry(&map, &key).is_some());
            map.with_table(|t| t.keys = list.clone()).unwrap();
            assert!(ctx.t_object_entry(&map, &key).is_none());
        });
    }

    #[test]
    fn own_entries_ignore_prototypes_and_freezing() {
        with_names(property_rules(), &[], |ctx| {
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let child = ctx.new_object_with(abi::OBJECT, &object).unwrap();
            let key = ctx.new_text("hidden").unwrap();
            let run = |id, args| ctx.intrinsic(id, args);
            assert!(run(Intrinsic::GetOwn, vec![object.clone(), key.clone()]).is_err());
            assert!(run(Intrinsic::SetOwn, vec![object.clone(), key.clone(), Value::int(1)]).is_err());
            run(Intrinsic::AddOwn, vec![object.clone(), key.clone(), Value::int(1)]).unwrap();
            assert!(run(Intrinsic::AddOwn, vec![object.clone(), key.clone(), Value::int(2)]).is_err());
            run(Intrinsic::Freeze, vec![object.clone()]).unwrap();
            run(Intrinsic::SetOwn, vec![object.clone(), key.clone(), Value::int(3)]).unwrap();
            assert_eq!(run(Intrinsic::GetOwn, vec![object, key.clone()]).unwrap().as_index(), Some(3));
            assert!(run(Intrinsic::GetOwn, vec![child.clone(), key.clone()]).is_err());
            assert!(run(Intrinsic::SetOwn, vec![child, key, Value::int(4)]).is_err());
        });
    }

    #[test]
    fn a_name_of_its_own_is_found_by_shape_and_never_listed() {
        with_names(property_rules(), &["\0\u{10f800}\u{10fc00}mark\u{1}c0", "seen"], |ctx| {
            let (known, seen) = (ctx.constant(0).clone(), ctx.constant(1).clone());
            let made = [(); 2].map(|_| ctx.intrinsic(Intrinsic::OwnName, vec![ctx.new_text("mark").unwrap()]).unwrap());
            assert!(!made[0].same(&made[1]) && !ctx.equal(&made[0], &made[1]).unwrap() && !ctx.equal(&made[0], &known).unwrap());
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let child = ctx.new_object_with(abi::OBJECT, &object).unwrap();
            ctx.t_define(&object, &seen, Value::int(1), true).unwrap();
            for (key, n) in [(&known, 2), (&made[0], 3)] {
                ctx.intrinsic(Intrinsic::AddOwn, vec![object.clone(), key.clone(), Value::int(n)]).unwrap();
            }
            assert_eq!(ctx.t_own_slot(&object, &known).unwrap().0.as_index(), Some(2));
            assert!(ctx.t_own_slot(&child, &known).is_none());
            for id in [Intrinsic::ObjectKeys, Intrinsic::OwnKeys] {
                let names = ctx.intrinsic(id, vec![object.clone()]).unwrap();
                assert_eq!(ctx.length(&names).unwrap(), 1);
            }
        });
    }

    #[test]
    fn an_own_entry_is_described_without_running_it() {
        with_names(property_rules(), &[], |ctx| {
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let names: Vec<Value> = ["seen", "unseen", "computed", "absent"].iter().map(|n| ctx.new_text(n).unwrap()).collect();
            ctx.t_define(&on, &names[0], Value::int(1), true).unwrap();
            ctx.t_define(&on, &names[1], Value::int(2), false).unwrap();
            let getter = Value::plain(Word::native(Intrinsic::Throw as u32));
            ctx.t_accessor(&on, &names[2], getter.clone(), false).unwrap();
            let shown = |name: &Value| ctx.t_own_entry(&on, name).unwrap();
            let seen = shown(&ctx.new_text("seen").unwrap()).unwrap();
            assert_eq!((seen.len(), seen[0].as_bool(), seen[1].as_index()), (2, Some(true), Some(1)));
            let unseen = shown(&ctx.new_text("unseen").unwrap()).unwrap();
            assert_eq!((unseen.len(), unseen[0].as_bool(), unseen[1].as_index()), (2, Some(false), Some(2)));
            let computed = shown(&names[2]).unwrap();
            assert_eq!((computed.len(), computed[0].as_bool()), (3, Some(true)));
            assert!(computed[1].same(&getter) && computed[2].is_nil());
            assert!(shown(&names[3]).is_none());
        });
    }

    #[test]
    fn a_field_is_read_for_another_receiver() {
        with_names(property_rules(), &[], |ctx| {
            let parent = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let receiver = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let (plain, own) = (ctx.new_text("plain").unwrap(), ctx.new_text("own").unwrap());
            ctx.set(&parent, plain.clone(), Value::int(5)).unwrap();
            ctx.set(&receiver, plain.clone(), Value::int(6)).unwrap();
            // The getter gives back what it is called on.
            ctx.t_accessor(&parent, &own, Value::plain(Word::native(Intrinsic::ToObject as u32)), false).unwrap();
            let read = |key: &Value| ctx.intrinsic(Intrinsic::GetFieldFor, vec![parent.clone(), key.clone(), receiver.clone()]).unwrap();
            assert_eq!(read(&plain).as_index(), Some(5));
            assert!(read(&own).same(&receiver));
        });
    }

    #[test]
    fn attribute_presence_does_not_invoke_an_own_or_inherited_getter() {
        with_names(property_rules(), &[], |ctx| {
            let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let child = ctx.new_object_with(abi::OBJECT, &proto).unwrap();
            let key = ctx.new_text("inside").unwrap();
            assert!(!ctx.has_attribute(&child, &key).unwrap());
            ctx.t_accessor(&proto, &key, Value::plain(Word::native(Intrinsic::Throw as u32)), false).unwrap();
            assert!(ctx.raw_get(&proto, &key).unwrap().is_none());
            assert!(ctx.has_own(&proto, &key).unwrap());
            assert!(!ctx.has_own(&child, &key).unwrap());
            assert_eq!(ctx.intrinsic(Intrinsic::HasOwn, vec![proto.clone(), key.clone()]).unwrap().as_bool(), Some(true));
            for holder in [proto, child] {
                assert_eq!(ctx.intrinsic(Intrinsic::HasAttribute, vec![holder, key.clone()]).unwrap().as_bool(), Some(true));
            }
        });
    }

    #[cfg(feature = "aot-buffer")]
    mod view_keys {
        use super::*;
        use lumen_common::buffer::ElemKind;

        fn view(ctx: &Context, flags: u32) -> ViewInfo {
            ViewInfo {
                buffer: ctx.object(Object::Bytes(vec![10, 11, 12].into())).unwrap(),
                offset: 1, len: 2, kind: ElemKind::U8, flags,
                proto: ctx.new_table(Table::new(abi::OBJECT)).unwrap(),
            }
        }

        #[cfg(target_pointer_width = "64")]
        #[test]
        fn length_sites_require_the_registered_property_and_an_unshadowed_live_view() {
            use crate::managed::dynamic::image::tests::with_methods;
            let methods = [
                (abi::ON_TYPED, 0, Intrinsic::Length as u32 | abi::PROPERTY),
                (abi::ON_TYPED, 1, Intrinsic::Length as u32),
            ];
            with_methods(property_rules(), &["elements", "length"], &methods, |ctx| {
                let info = view(ctx, abi::TYPED_LENIENT);
                let a = ctx.typed_make(info.clone()).unwrap();
                let b = ctx.typed_make(info.clone()).unwrap();
                let name = ctx.constant(0);
                assert!(ctx.t_view_length_site(&a, ctx.constant(1)).is_none());
                let site = ctx.t_view_length_site(&a, name).unwrap();
                assert_eq!(site.key, table::proto_key(&info.proto));
                assert_eq!(site.shape, abi::PACKED_SHAPE);
                assert_eq!(site.slot, abi::LENGTH_SLOT);
                assert_eq!(ctx.t_field(&a, name, false).unwrap().as_index(), Some(2));
                // Ordinary assignment cannot shadow a read-only property.
                assert!(ctx.set_field(&a, name, Value::int(31)).is_err());
                assert!(ctx.t_view_length_site(&a, name).is_some());
                // Defining an own setter can. Its absent getter reads NIL.
                ctx.t_accessor(&a, name, Value::plain(Word::native(Intrinsic::Throw as u32)), true).unwrap();
                assert!(ctx.t_view_length_site(&a, name).is_none());
                assert!(ctx.has_own(&a, name).unwrap());
                assert!(ctx.t_field(&a, name, false).unwrap().is_nil());
                let inherited = ctx.t_view_length_site(&b, name).unwrap();
                ctx.t_accessor(&info.proto, name, Value::plain(Word::native(Intrinsic::Throw as u32)), false).unwrap();
                assert_ne!(inherited.changes, table::changes());
                assert!(ctx.t_view_length_site(&b, name).is_none());
            });
        }

        #[test]
        fn canonical_numeric_keys_never_reach_the_prototype() {
            with_names(property_rules().with(Rules::IGNORED_WRITES), &[], |ctx| {
                let info = view(ctx, abi::TYPED_LENIENT);
                let a = ctx.typed_make(info.clone()).unwrap();
                let zero = ctx.new_text("0").unwrap();
                ctx.set(&a, Value::num(-0.0), Value::int(32)).unwrap();
                assert_eq!(ctx.get(&a, &zero).unwrap().as_index(), Some(32));
                assert!(ctx.contains(&a, &zero).unwrap());
                assert!(!ctx.t_delete(&a, &zero).unwrap());
                ctx.set_field(&a, &ctx.new_text("1").unwrap(), Value::int(31)).unwrap();
                assert_eq!(ctx.get(&a, &Value::int(1)).unwrap().as_index(), Some(31));
                for spelling in ["-0", "2", "-1", "1.5", "1e+21", "1e-7", "NaN", "Infinity", "-Infinity", "4294967295"] {
                    let key = ctx.new_text(spelling).unwrap();
                    ctx.raw_set(&info.proto, key.clone(), Value::int(14)).unwrap();
                    ctx.set(&a, key.clone(), Value::int(8)).unwrap();
                    assert!(ctx.get(&a, &key).unwrap().is_nil(), "{spelling}");
                    assert!(ctx.raw_get(&a, &key).unwrap().is_none());
                    assert!(!ctx.contains(&a, &key).unwrap());
                    assert_eq!(ctx.intrinsic(Intrinsic::HasAttribute, vec![a.clone(), key.clone()]).unwrap().as_bool(), Some(false));
                    assert!(ctx.t_delete(&a, &key).unwrap());
                }
                assert!(ctx.typed_fields(&a).is_none());
                assert_eq!(ctx.get(&a, &zero).unwrap().as_index(), Some(32));
            });
        }

        #[test]
        fn named_properties_share_keys_with_fields_but_stay_per_view() {
            with_names(property_rules(), &[], |ctx| {
                let info = view(ctx, abi::TYPED_LENIENT);
                let a = ctx.typed_make(info.clone()).unwrap();
                let b = ctx.typed_make(info.clone()).unwrap();
                let child = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                let owners = || child.payload().unwrap().strong();
                let initial = owners();
                for spelling in ["02", "1.0", "1e0", "+1", " 1", "1e-07", "1e21", "9007199254740993", "NaN "] {
                    let key = ctx.new_text(spelling).unwrap();
                    ctx.raw_set(&info.proto, key.clone(), Value::int(8)).unwrap();
                    ctx.set(&a, key.clone(), child.clone()).unwrap();
                    assert!(ctx.field(&a, &key).unwrap().same(&child), "{spelling}");
                    assert_eq!(ctx.get(&b, &key).unwrap().as_index(), Some(8));
                    assert_eq!(owners(), initial + 1);
                    assert!(ctx.t_delete(&a, &key).unwrap());
                    assert_eq!(owners(), initial);
                    assert_eq!(ctx.get(&a, &key).unwrap().as_index(), Some(8));
                }
                let key = ctx.new_text("false").unwrap();
                ctx.set(&a, Value::bool(false), Value::int(13)).unwrap();
                assert_eq!(ctx.raw_get(&a, &key).unwrap().unwrap().as_index(), Some(13));
                assert!(ctx.raw_get(&b, &key).unwrap().is_none());
                let symbol = crate::managed::dynamic::text::to_symbol(ctx, &[ctx.new_text("1").unwrap()]).unwrap();
                ctx.set(&a, symbol.clone(), Value::int(4)).unwrap();
                assert_eq!(ctx.get(&a, &symbol).unwrap().as_index(), Some(4));
                assert_eq!(ctx.get(&a, &Value::int(1)).unwrap().as_index(), Some(12));
            });
        }

        #[test]
        fn invalid_stores_still_convert_and_a_partial_fixed_view_is_inert() {
            with_names(property_rules(), &[], |ctx| {
                let info = view(ctx, abi::TYPED_LENIENT);
                let a = ctx.typed_make(info.clone()).unwrap();
                let symbol = crate::managed::dynamic::text::to_symbol(ctx, &[ctx.new_text("1").unwrap()]).unwrap();
                for key in [Value::num(f64::NAN), Value::num(0.5), Value::int(-1), ctx.new_text("-0").unwrap()] {
                    assert_eq!(ctx.set(&a, key, symbol.clone()).err(), Some(EXCEPTION));
                    assert_eq!(ctx.pending.take(), TYPE);
                }
                ctx.edit_bytes(&info.buffer, |b| { b.truncate(2); Some(()) }).unwrap();
                assert_eq!(ctx.length(&a).unwrap(), 0);
                assert!(ctx.get(&a, &Value::int(0)).unwrap().is_nil());
                ctx.set(&a, Value::int(0), Value::int(9)).unwrap();
                ctx.edit_bytes(&info.buffer, |b| { b.push(5); Some(()) }).unwrap();
                assert_eq!(ctx.get(&a, &Value::int(0)).unwrap().as_index(), Some(11));
                ctx.typed_update(&a, |t| t.release());
                assert_eq!(ctx.set(&a, Value::int(0), symbol).err(), Some(EXCEPTION));
                assert_eq!(ctx.pending.take(), TYPE);
            });
        }

        #[test]
        fn view_enumeration_distinguishes_own_names_symbols_and_elements() {
            with_names(property_rules(), &[], |ctx| {
                let info = view(ctx, abi::TYPED_LENIENT);
                let a = ctx.typed_make(info.clone()).unwrap();
                let named = ctx.new_text("02").unwrap();
                let symbol = crate::managed::dynamic::text::to_symbol(ctx, &[ctx.new_text("1").unwrap()]).unwrap();
                ctx.set(&a, symbol.clone(), Value::int(9)).unwrap();
                ctx.set(&a, named.clone(), Value::int(8)).unwrap();
                ctx.set(&a, Value::bool(false), Value::int(7)).unwrap();
                let keys = ctx.iterate_own(&a, 1).unwrap();
                let values = ctx.iterate_own(&a, 0).unwrap();
                let pairs = ctx.iterate_own(&a, 2).unwrap();
                for (key, n) in [("0", 11), ("1", 12), ("02", 8), ("false", 7)] {
                    let expected = ctx.new_text(key).unwrap();
                    assert!(ctx.identical(&ctx.advance(&keys).unwrap().unwrap(), &expected));
                    assert_eq!(ctx.advance(&values).unwrap().unwrap().as_index(), Some(n));
                    let pair = ctx.advance(&pairs).unwrap().unwrap();
                    assert!(ctx.identical(&ctx.get(&pair, &Value::int(0)).unwrap(), &expected));
                    assert_eq!(ctx.get(&pair, &Value::int(1)).unwrap().as_index(), Some(n));
                }
                for it in [&keys, &values, &pairs] { assert!(ctx.advance(it).unwrap().is_none()); }
                let symbols = ctx.intrinsic(Intrinsic::SymbolKeys, vec![a.clone()]).unwrap();
                assert_eq!(ctx.length(&symbols).unwrap(), 1);
                assert!(ctx.get(&symbols, &Value::int(0)).unwrap().same(&symbol));
                let copied = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                ctx.intrinsic(Intrinsic::ObjectAssign, vec![copied.clone(), a.clone()]).unwrap();
                assert_eq!(ctx.get(&copied, &named).unwrap().as_index(), Some(8));
                assert_eq!(ctx.get(&copied, &symbol).unwrap().as_index(), Some(9));
                assert_eq!(ctx.get(&copied, &ctx.new_text("1").unwrap()).unwrap().as_index(), Some(12));
                let elements = ctx.iterate(&a, 0).unwrap();
                for n in [11, 12] { assert_eq!(ctx.advance(&elements).unwrap().unwrap().as_index(), Some(n)); }
                assert!(ctx.advance(&elements).unwrap().is_none());
                ctx.edit_bytes(&info.buffer, |b| { b.truncate(2); Some(()) }).unwrap();
                assert_eq!(ctx.every_key(&a).unwrap().len(), 2);
            });
        }

        #[test]
        fn typed_accessors_use_the_view_as_receiver_and_reject_numeric_keys() {
            with_names(property_rules(), &[], |ctx| {
                let a = ctx.typed_make(view(ctx, abi::TYPED_LENIENT)).unwrap();
                let length = Value::plain(Word::native(Intrinsic::Length as u32));
                for spelling in ["0", "2", "-0", "NaN"] {
                    let key = ctx.new_text(spelling).unwrap();
                    assert_eq!(ctx.t_accessor(&a, &key, length.clone(), false).err(), Some(EXCEPTION));
                    assert_eq!(ctx.pending.take(), TYPE);
                }
                assert!(ctx.typed_fields(&a).is_none());
                let hidden = ctx.new_text("hidden").unwrap();
                ctx.intrinsic(Intrinsic::DefineAccessor, vec![a.clone(), hidden.clone(), length.clone()]).unwrap();
                assert_eq!(ctx.get(&a, &hidden).unwrap().as_index(), Some(2));
                assert!(ctx.raw_get(&a, &hidden).unwrap().unwrap().is_nil());
                assert!(ctx.contains(&a, &hidden).unwrap());
                assert_eq!(ctx.every_key(&a).unwrap().len(), 3);
                let visible = ctx.new_text("02").unwrap();
                ctx.set(&a, visible.clone(), Value::int(5)).unwrap();
                ctx.t_accessor(&a, &visible, Value::plain(Word::native(Intrinsic::Throw as u32)), false).unwrap();
                let keys = ctx.iterate_own(&a, 1).unwrap();
                for key in ["0", "1", "02"] {
                    assert!(ctx.identical(&ctx.advance(&keys).unwrap().unwrap(), &ctx.new_text(key).unwrap()));
                }
                assert!(ctx.advance(&keys).unwrap().is_none());
                assert!(ctx.raw_get(&a, &visible).unwrap().is_some());
                assert_eq!(ctx.intrinsic(Intrinsic::HasAttribute, vec![a.clone(), visible.clone()]).unwrap().as_bool(), Some(true));
                ctx.t_accessor(&a, &visible, length, false).unwrap();
                let values = ctx.iterate_own(&a, 0).unwrap();
                for n in [11, 12, 2] { assert_eq!(ctx.advance(&values).unwrap().unwrap().as_index(), Some(n)); }
                assert!(ctx.advance(&values).unwrap().is_none());
            });
        }

        #[test]
        fn strict_and_non_text_views_keep_their_own_bounds_policy() {
            for (rules, flags) in [(property_rules(), 0), (Rules::default(), abi::TYPED_LENIENT)] {
                with_names(rules, &[], |ctx| {
                    let info = view(ctx, flags);
                    let a = ctx.typed_make(info.clone()).unwrap();
                    let key = ctx.new_text("02").unwrap();
                    assert_eq!(ctx.set(&a, key, Value::int(9)).err(), Some(EXCEPTION));
                    assert_eq!(ctx.pending.take(), TYPE);
                    ctx.edit_bytes(&info.buffer, |b| { b.truncate(2); Some(()) }).unwrap();
                    assert_eq!(ctx.length(&a).unwrap(), 1);
                    if flags == 0 {
                        assert_eq!(ctx.set(&a, Value::int(1), Value::int(9)).err(), Some(EXCEPTION));
                        assert_eq!(ctx.pending.take(), abi::BOUNDS);
                    }
                });
            }
        }

        #[cfg(target_pointer_width = "64")]
        #[test]
        fn oversized_fixed_views_do_not_expose_a_truncated_limit() {
            with_module(|ctx| {
                let mut info = view(ctx, abi::TYPED_LENIENT);
                info.len = u32::MAX as usize + 1;
                let fixed = ctx.typed_make(info.clone()).unwrap();
                assert_eq!(fixed.payload().unwrap().borrow().view, no_view());
                info.flags |= abi::TYPED_TRACKING;
                let tracking = ctx.typed_make(info).unwrap();
                assert_ne!(tracking.payload().unwrap().borrow().view, no_view());
            });
        }
    }

    #[test]
    fn list_descriptors_hide_dense_words_and_use_one_property_for_both_spellings() {
        with_names(property_rules(), &["1", "3", "01"], |ctx| {
            let list = ctx.new_list(abi::LIST, vec![Value::num(8.), Value::num(9.)]).unwrap();
            let key = Value::int(1);
            let fail = Value::plain(Word::native(Intrinsic::Throw as u32));
            ctx.t_accessors(&list, ctx.constant(0), Some(fail.clone()), Some(fail.clone())).unwrap();
            assert!(ctx.t_item(&list, &key).is_none());
            assert!(!ctx.t_set_item(&list, &key, &Value::num(7.)));
            for k in [&key, ctx.constant(0)] {
                assert!(ctx.has_attribute(&list, k).unwrap());
                assert!(matches!(ctx.t_raw(&list, abi::LIST, k).unwrap(), Raw::Getset(..)));
            }
            ctx.t_define(&list, &key, Value::num(5.), false).unwrap();
            assert_eq!(list.read_table(|t| t.first_keys().count()), Some(0));
            assert_eq!(ctx.get(&list, ctx.constant(0)).unwrap().as_num(), Some(5.));
            ctx.set(&list, key.clone(), Value::num(6.)).unwrap();
            assert_eq!(ctx.get(&list, ctx.constant(0)).unwrap().as_num(), Some(6.));
            ctx.remove(&list, &key).unwrap();
            assert!(!ctx.has_attribute(&list, ctx.constant(0)).unwrap());
            ctx.t_accessors(&list, &Value::int(3), Some(fail), None).unwrap();
            assert_eq!(ctx.length(&list).unwrap(), 4);
            assert!(ctx.has_attribute(&list, ctx.constant(1)).unwrap());
            ctx.set(&list, ctx.constant(2).clone(), Value::num(4.)).unwrap();
            ctx.t_resize_list(&list, &Value::int(1)).unwrap();
            ctx.t_resize_list(&list, &Value::int(4)).unwrap();
            assert!(!ctx.has_attribute(&list, &Value::int(3)).unwrap());
            assert_eq!(ctx.get(&list, ctx.constant(2)).unwrap().as_num(), Some(4.));
        });
    }

    #[test]
    fn list_index_spellings_share_slots_and_holes() {
        with_names(property_rules(), &[], |ctx| {
            let item = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let list = ctx.new_list(abi::LIST, vec![Value::NIL, item.clone()]).unwrap();
            let one = ctx.new_text("1").unwrap();
            let three = ctx.new_text("3").unwrap();
            assert!(ctx.get(&list, &one).unwrap().same(&item));
            assert!(ctx.raw_get(&list, &one).unwrap().unwrap().same(&item));
            ctx.set(&list, one.clone(), Value::int(7)).unwrap();
            assert_eq!(ctx.get(&list, &Value::num(1.0)).unwrap().as_index(), Some(7));
            ctx.raw_set(&list, three.clone(), Value::int(9)).unwrap();
            assert_eq!(ctx.length(&list).unwrap(), 4);
            assert!(ctx.lookup(&list, &ctx.new_text("2").unwrap()).unwrap().is_none());
            assert_eq!(ctx.remove(&list, &three).unwrap().unwrap().as_index(), Some(9));
            assert!(ctx.raw_get(&list, &Value::int(3)).unwrap().is_none());
            assert_eq!(ctx.length(&list).unwrap(), 4);

            let prototype = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.set(&prototype, three.clone(), Value::int(8)).unwrap();
            ctx.t_set_prototype(&list, prototype).unwrap();
            assert_eq!(ctx.get(&list, &three).unwrap().as_index(), Some(8));
            assert_eq!(ctx.get(&list, &Value::int(3)).unwrap().as_index(), Some(8));
        });
    }

    #[test]
    fn list_index_spellings_keep_other_properties_separate() {
        with_names(property_rules(), &[], |ctx| {
            let list = ctx.new_list(abi::LIST, vec![Value::int(5), Value::int(6)]).unwrap();
            for spelling in ["", "01", "-0", "+1", "1.0", "1e0", " 1", "1 ", "4294967295", "4294967296", "00000000001"] {
                let key = ctx.new_text(spelling).unwrap();
                ctx.set(&list, key.clone(), Value::int(11)).unwrap();
                assert_eq!(ctx.get(&list, &key).unwrap().as_index(), Some(11));
            }
            assert_eq!(ctx.get(&list, &Value::num(-0.0)).unwrap().as_index(), Some(5));
            assert_eq!(ctx.get(&list, &Value::num(f64::from(u32::MAX))).unwrap().as_index(), Some(11));
            ctx.set(&list, Value::num(-1.0), Value::int(15)).unwrap();
            assert_eq!(ctx.get(&list, &ctx.new_text("-1").unwrap()).unwrap().as_index(), Some(15));
            let one = ctx.new_text("1").unwrap();
            let symbol = crate::managed::dynamic::text::to_symbol(ctx, core::slice::from_ref(&one)).unwrap();
            ctx.set(&list, symbol.clone(), Value::int(16)).unwrap();
            assert_eq!(ctx.get(&list, &symbol).unwrap().as_index(), Some(16));
            assert_eq!(ctx.get(&list, &one).unwrap().as_index(), Some(6));
            assert_eq!(ctx.length(&list).unwrap(), 2);
            let last = ctx.new_text("4294967294").unwrap();
            assert_eq!(ctx.t_item_key(&list, abi::LIST, ctx.rules(), &last).unwrap(), Some(4_294_967_294));
        });
    }

    #[test]
    fn list_index_spellings_leave_maps_and_other_index_rules_alone() {
        let separate = |ctx: &Context, on: Value| {
            let one = ctx.new_text("1").unwrap();
            ctx.set(&on, Value::int(1), Value::int(3)).unwrap();
            ctx.set(&on, one.clone(), Value::int(4)).unwrap();
            assert_eq!(ctx.get(&on, &Value::int(1)).unwrap().as_index(), Some(3));
            assert_eq!(ctx.get(&on, &one).unwrap().as_index(), Some(4));
        };
        with_names(property_rules(), &[], |ctx| separate(ctx, ctx.new_table(Table::new(abi::MAP)).unwrap()));
        with_module(|ctx| separate(ctx, ctx.new_list(abi::LIST, vec![Value::NIL, Value::NIL]).unwrap()));
    }
}

/// What tells receivers apart in a method site's cache: the shape and the prototype of a table
/// whose shape names its fields, as [`abi::Direct`] has them, or zeros and the receiver itself for a class.
fn site_key(t: &Table, on: &Value) -> Option<(u64, u64, Option<Handle>)> {
    if t.shaped_alone() { return Some((t.direct.shape, t.direct.proto, t.proto.handle())); }
    (t.kind == abi::CLASS).then(|| (0, 0, on.handle()))
}

/// Mark `t` so that its changes of the entries `names`, or all of them, count in [`table::changes`]. Marking is no
/// change.
pub(super) fn watch_table(t: &Value, names: table::Names) {
    let watch = |v: &Value| {
        if v.read_table(|t| t.overlooks(names)) == Some(true) {
            v.edit_table(|t| if t.watch(names) { t.expose(); });
        }
    };
    watch(t);
    if let Some(fields) = t.collection_fields() { watch(&fields); }
}

#[cfg(all(test, target_pointer_width = "64"))]
mod own_native_tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;

    fn native(id: Intrinsic) -> Value { Value::plain(Word::native(id as u32)) }

    fn called(ctx: &Context, on: &Value, site: u32, name: u32) -> Word {
        let mut regs = [Value::NIL, on.clone()];
        // SAFETY: the module owns the constant and both register words are live throughout.
        let status = unsafe {
            lumen_d1_get_called(ctx as *const Context as *mut Context, regs.as_mut_ptr().cast::<Word>(), 0, 1, site, name)
        };
        assert_eq!(status, crate::aot_abi::OK);
        regs[0].word()
    }

    fn token(on: &Value) -> u32 { on.read_table(|t| t.direct.own_native).unwrap() }

    #[test]
    fn own_native_dictionary_replacement_deletion_and_accessor() {
        with_names(Rules::FIELDS_ARE_KEYS, &["f"], |ctx| {
            let on = ctx.new_table(Table::new(abi::MAP)).unwrap();
            let key = ctx.new_text("f").unwrap();
            ctx.raw_set(&on, key.clone(), native(Intrinsic::Floor)).unwrap();
            assert_eq!(on.read_table(|t| t.fixed.is_none()), Some(true));
            let owners = on.payload().unwrap().strong();
            assert_eq!(called(ctx, &on, 1, 0), Word::native(Intrinsic::Floor as u32));
            let first = token(&on);
            assert_ne!(first, 0);
            assert_eq!(on.payload().unwrap().strong(), owners);
            assert!(ctx.method_at_site(0, &on, true).is_some());
            assert!(ctx.method_at_site(0, &on, false).is_none());
            assert!(on.replace_plain_at(0, &key, Value::NIL).is_err());
            ctx.raw_set(&on, key.clone(), native(Intrinsic::Ceil)).unwrap();
            assert_eq!(token(&on), 0);
            assert!(ctx.method_at_site(0, &on, true).is_none());
            assert_eq!(called(ctx, &on, 1, 0), Word::native(Intrinsic::Ceil as u32));
            assert_ne!(token(&on), first);
            assert!(ctx.t_remove_own(&on, &key).unwrap());
            assert!(ctx.method_at_site(0, &on, true).is_none());
            let hash = ctx.hash(&key).unwrap();
            on.with_table(|t| {
                let pair = Getset { get: native(Intrinsic::Floor), set: Value::NIL, configurable: true };
                t.put(hash, &key, Prop::Getset(alloc::boxed::Box::new(pair)), |k| k.same(&key))
            });
            assert!(ctx.t_read_called(Some(0), &on, ctx.constant(0)).is_none());
            assert_eq!(token(&on), 0);
        });
    }

    #[test]
    fn own_native_distinguishes_same_shape_receivers_and_slot_records() {
        with_names(Rules::FIELDS_ARE_KEYS, &["f", "g"], |ctx| {
            let object = |id| {
                let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                ctx.raw_set(&on, ctx.constant(0).clone(), native(id)).unwrap();
                ctx.raw_set(&on, ctx.constant(1).clone(), native(Intrinsic::Round)).unwrap();
                on
            };
            let a = object(Intrinsic::Floor);
            let b = object(Intrinsic::Ceil);
            let shape = |on: &Value| on.read_table(|t| t.shape_at(0)).flatten().unwrap();
            assert_eq!(shape(&a), shape(&b));
            assert_eq!(called(ctx, &a, 1, 0), Word::native(Intrinsic::Floor as u32));
            let first = token(&a);
            assert_ne!(first, 0);
            assert_eq!(a.read_table(|t| t.direct.writes), Some(0));
            assert_eq!(called(ctx, &a, 2, 1), Word::native(Intrinsic::Round as u32));
            assert_eq!(token(&a), first);
            assert_eq!(called(ctx, &b, 1, 0), Word::native(Intrinsic::Ceil as u32));
            assert_ne!(token(&b), first);
            assert!(ctx.method_at_site(0, &a, true).is_none());
            ctx.keep_record(0, &a, &Value::NIL, false, 1, ctx.constant(1), |_, _| true);
            assert_eq!(ctx.state().methods.borrow()[0].slot, 1);
            assert!(ctx.method_at_site(0, &a, true).is_none());
            assert_eq!(called(ctx, &a, 1, 0), Word::native(Intrinsic::Floor as u32));
            assert_eq!(ctx.state().methods.borrow()[0].slot, 0);
            ctx.raw_set(&a, ctx.constant(0).clone(), Value::int(42)).unwrap();
            assert!(ctx.method_at_site(1, &a, true).is_none());
            assert_eq!(called(ctx, &a, 1, 0), Value::int(42).word());
            assert_eq!(token(&a), 0);
        });
    }

    #[test]
    fn own_native_never_reuses_a_token_after_drop_or_exhaustion() {
        with_names(Rules::FIELDS_ARE_KEYS, &["m"], |ctx| {
            let make = || {
                let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                ctx.raw_set(&on, ctx.constant(0).clone(), native(Intrinsic::Abs)).unwrap();
                on
            };
            let mut last = 0;
            for _ in 0..128 {
                let on = make();
                assert!(ctx.method_at_site(0, &on, true).is_none());
                called(ctx, &on, 1, 0);
                assert!(token(&on) > last);
                last = token(&on);
            }
            ctx.state().own_native.set(u32::MAX - 2);
            let on = make();
            called(ctx, &on, 1, 0);
            assert_eq!(token(&on), u32::MAX - 1);
            let other = make();
            assert_eq!(called(ctx, &other, 1, 0), Word::native(Intrinsic::Abs as u32));
            assert_eq!(token(&other), 0);
            assert!(ctx.method_at_site(0, &other, true).is_none());
            ctx.raw_set(&on, ctx.constant(0).clone(), native(Intrinsic::Round)).unwrap();
            assert_eq!(called(ctx, &on, 1, 0), Word::native(Intrinsic::Round as u32));
            assert_eq!(token(&on), 0);
        });
    }

    #[test]
    fn own_native_declines_weak_scope_roles_and_no_site() {
        for rules in [Rules::FIELDS_ARE_KEYS, Rules::FIELDS_ARE_KEYS.with(Rules::FIELD_ROLES)] {
            with_names(rules, &["m"], |ctx| {
                let on = ctx.new_table(Table::new(abi::MAP)).unwrap();
                ctx.raw_set(&on, ctx.new_text("m").unwrap(), native(Intrinsic::Abs)).unwrap();
                called(ctx, &on, 0, 0);
                assert_eq!(token(&on), 0);
                if rules.has(Rules::FIELD_ROLES) {
                    called(ctx, &on, 1, 0);
                    assert_eq!(token(&on), 0);
                }
                on.with_table(|t| t.weak = WEAK_VALUES);
                called(ctx, &on, 1, 0);
                assert_eq!(token(&on), 0);
                on.with_table(|t| { t.weak = 0; t.scope = true; });
                called(ctx, &on, 1, 0);
                assert_eq!(token(&on), 0);
                assert!(ctx.state().methods.borrow().is_empty());
            });
        }
    }
}
