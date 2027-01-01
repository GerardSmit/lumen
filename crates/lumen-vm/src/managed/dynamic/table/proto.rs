//! Prototype chains, classes, hooks, accessors and built-in methods.
use alloc::string::String;
use alloc::vec;
use super::access::{Raw, TextProperty, Want};
use super::*;

/// A prototype can itself be a text wrapper. An implied property stops the
/// search for an inherited setter even though there is no stored descriptor.
enum Own {
    Stored(Prop),
    Text(Value, TextProperty),
}

/// The hooks that maps or sets with the prototype `proto` do not inherit, one bit each, while the count of changes
/// is `changes`.
#[derive(Default)]
pub(in crate::managed::dynamic) struct Unhooked { proto: Value, changes: u32, lacks: u64 }

/// The bit in [`Unhooked::lacks`] for the method `id` of maps and sets, in what [`Context::t_inherits_library`] keeps.
#[cfg(target_pointer_width = "64")]
fn entry_method(id: Intrinsic) -> u64 {
    use Intrinsic as I;
    [I::MapGet, I::MapSet, I::MapHas, I::MapDelete, I::MapClear, I::SetAdd].iter().position(|&i| i == id).map_or(0, |at| 1 << at)
}

/// Guard bits: what the roles held by a prototype change about its objects.
pub(in crate::managed::dynamic) const GUARD_READ: u8 = 1;
pub(in crate::managed::dynamic) const GUARD_WRITE: u8 = 2;
pub(in crate::managed::dynamic) const GUARD_ERASE: u8 = 4;
pub(in crate::managed::dynamic) const GUARD_MEMBERS: u8 = 8;
pub(in crate::managed::dynamic) const GUARD_CALL: u8 = 16;
/// `bytecode::CmpOp::Lt`.
const LT: u32 = 2;

/// The `ON_*` kind that the native `native` makes values of, when such a value is its instance.
fn makes(native: &Value) -> Option<u8> {
    match Intrinsic::from_id(native.word().bits as u32)? {
        Intrinsic::RegexCompile => Some(abi::ON_REGEX),
        _ => None,
    }
}

/// The `ON_*` kind of a value that has neither fields nor a prototype of its own, so that a name on it reaches
/// [`Context::t_builtin`] first.
pub(super) fn own_nothing(v: &Value) -> Option<u8> {
    match v.tag() {
        abi::TEXT | abi::SHORT => (v.word().aux & abi::TEXT_SYMBOL == 0).then_some(abi::ON_TEXT),
        abi::REF => match &v.payload()?.try_borrow().ok()?.kind {
            #[cfg(feature = "aot-regex")]
            Kind::Dynamic(Object::Regex(_)) => Some(abi::ON_REGEX),
            Kind::Dynamic(Object::Iterator(_)) => Some(abi::ON_ITERATOR),
            _ => None,
        },
        _ => None,
    }
}

impl Context {
    /// Visit `start`, then the ancestors that follow it: a class can list them
    /// in resolution order, anything else continues along its prototype. For a function
    /// the table with its fields comes next, and nothing after that. No object is its own ancestor (see
    /// [`Context::t_set_prototype`]), so this ends.
    pub(super) fn t_walk<R>(
        &self, start: &Value, mut visit: impl FnMut(&Value) -> Res<Option<R>>,
    ) -> Res<Option<R>> {
        let mut cur = start.clone();
        loop {
            let Some((next, linear)) = cur.read_table(|t| (t.proto.clone(), t.linear.len())) else {
                let Some(fields) = self.t_function_fields(&cur)? else { return Ok(None) };
                return Ok(match visit(&cur)? { None => visit(&fields)?, found => found });
            };
            if let Some(r) = visit(&cur)? { return Ok(Some(r)); }
            if linear > 0 {
                for i in 0..linear {
                    let Some(base) = cur.read_table(|t| t.linear.get(i).cloned()).flatten() else { break };
                    if let Some(r) = visit(&base)? { return Ok(Some(r)); }
                }
                return Ok(None);
            }
            cur = next;
        }
    }

    /// Visit what a receiver inherits from, nearest first, without the receiver.
    pub(super) fn t_walk_from<R>(
        &self, on: &Value, mut visit: impl FnMut(&Value) -> Res<Option<R>>,
    ) -> Res<Option<R>> {
        let Some((proto, linear)) = on.read_table(|t| (t.proto.clone(), t.linear.len())) else { return Ok(None) };
        if linear == 0 { return self.t_walk(&proto, visit); }
        for i in 0..linear {
            let Some(base) = on.read_table(|t| t.linear.get(i).cloned()).flatten() else { break };
            if let Some(r) = visit(&base)? { return Ok(Some(r)); }
        }
        Ok(None)
    }

    /// The value and its ancestors in resolution order.
    pub(in crate::managed::dynamic) fn t_chain(&self, v: &Value) -> Res<Vec<Value>> {
        let mut out = Vec::new();
        self.push(&mut out, v.clone())?;
        self.t_walk_from(v, |c| {
            self.push(&mut out, c.clone())?;
            Ok(None::<()>)
        })?;
        Ok(out)
    }

    pub(super) fn t_own_prop(&self, class: &Value, key: &Value, hash: u64) -> Option<Prop> {
        match self.t_own_named(class, key, hash).ok()?? {
            Own::Stored(prop) => Some(prop),
            Own::Text(text, property) => property.read(self, &text).ok().map(Prop::Plain),
        }
    }

    fn t_own_named(&self, class: &Value, key: &Value, hash: u64) -> Res<Option<Own>> {
        let fields = class.read_table(|t| {
            if t.separate { Some(t.properties.clone()) } else { t.text_elements().cloned() }
        }).flatten();
        let table = match &fields {
            Some(text) if text.is_text() => {
                if let Some(property) = self.t_text_property(text, key)? { return Ok(Some(Own::Text(text.clone(), property))); }
                class
            }
            Some(fields) => fields,
            None => class,
        };
        Ok(self.t_stored_prop(table, key, hash).map(Own::Stored))
    }

    fn t_stored_prop(&self, class: &Value, key: &Value, hash: u64) -> Option<Prop> {
        let me = class.handle()?;
        let hint = self.name_hint(key).map(|(_, hint)| &hint.field);
        let known = class.read_table(|t| match hint {
            _ if t.bare() => Some(None),
            Some(at) => t.plain_at(at.get() as usize, key).map(|v| Some(Prop::Plain(v))),
            None => Some(t.find_prop(hash, |k| self.t_same(me, k, key))),
        })?;
        if let Some(found) = known { return found; }
        let hint = hint?;
        let (at, adopt, prop) = class.read_table(|t| {
            let at = t.find(hash, |k| self.t_same(me, k, key))?;
            hint.set(at as u32);
            Some((at, key.is_text() && !t.key_is(at, key), t.prop(at)))
        }).flatten()?;
        if adopt { class.adjust_table(|t| t.adopt_key(at, key)); }
        prop
    }

    pub(super) fn t_is_function(&self, v: &Value) -> bool {
        v.tag() == abi::NATIVE || v.with_function(|_| ()).is_some()
    }

    pub(super) fn t_bind(&self, function: &Value, receiver: &Value) -> Res<Value> {
        self.intrinsic(Intrinsic::Bind, vec![function.clone(), receiver.clone()])
    }

    /// A field found on the prototypes of an object.
    pub(super) fn t_inherited(&self, on: &Value, kind: u32, key: &Value, want: Want) -> Res<Option<Value>> {
        let hash = self.hash(key)?;
        let found = self.t_walk_from(on, |class| self.t_own_named(class, key, hash))?;
        match found {
            None => Ok(None),
            Some(_) if want.presence => Ok(Some(Value::NIL)),
            Some(Own::Text(text, property)) => property.read(self, &text).map(Some),
            Some(Own::Stored(Prop::Plain(v) | Prop::Locked(_, v))) => self.t_member(on, kind, v, want).map(Some),
            Some(Own::Stored(Prop::Getset(g))) => self.t_call_getter(on, &g.get).map(Some),
        }
    }

    /// The function a method call on `on` reaches, unbound, when the read would bind `on` to it as
    /// its first argument: an unbound function on the prototypes, where `on` holds no field of
    /// that name and its holder takes over no reads and has no members. None otherwise.
    pub(super) fn t_plain_method(&self, on: &Value, name: &Value) -> Res<Option<Value>> {
        if on.table_kind() != Some(abi::OBJECT) || !self.rules().has(Rules::BINDS_METHODS) { return Ok(None); }
        if self.t_guard(on, abi::OBJECT) & (GUARD_READ | GUARD_MEMBERS) != 0 { return Ok(None); }
        if !matches!(self.t_raw(on, abi::OBJECT, name)?, Raw::Absent) { return Ok(None); }
        let hash = self.hash(name)?;
        let found = self.t_walk_from(on, |class| Ok(self.t_own_prop(class, name, hash)))?;
        Ok(match found {
            Some(Prop::Plain(f)) if f.with_function(|g| g.unbound()) == Some(true) => Some(f),
            _ => None,
        })
    }

    /// A member found on a prototype or a class, as a read of `on` presents it: its `MemberRead`
    /// role runs, and a function binds the receiver unless the receiver is a class.
    pub(super) fn t_member(&self, on: &Value, kind: u32, v: Value, want: Want) -> Res<Value> {
        let roles = self.rules().has(Rules::FIELD_ROLES);
        if roles && v.table_kind() == Some(abi::OBJECT) {
            if let Some(read) = self.hook(&v, Hook::MemberRead) {
                let (receiver, owner) = if kind == abi::CLASS { (Value::NIL, on.clone()) } else { (on.clone(), self.t_holder(on, kind)) };
                return self.call_value(&read, vec![v, receiver, owner]);
            }
        }
        let binds = !want.call && !(roles && kind == abi::CLASS) && self.rules().has(Rules::BINDS_METHODS);
        if binds && self.t_is_function(&v) { return self.t_bind(&v, on); }
        Ok(v)
    }

    /// The table whose roles apply to `on`: the prototype of an object, the metaclass of a class.
    pub(in crate::managed::dynamic) fn t_holder(&self, on: &Value, kind: u32) -> Value {
        on.read_table(|t| if kind == abi::CLASS { t.meta.clone() } else { t.proto.clone() }).unwrap_or(Value::NIL)
    }

    /// The function a role is spelled as, found from `start` itself on.
    pub(in crate::managed::dynamic) fn t_role(&self, start: &Value, hook: Hook) -> Option<Value> {
        let index = *self.state().module.hooks.get(hook as usize)?;
        if index == abi::NONE { return None; }
        start.table_kind()?;
        let name = self.constant(index).clone();
        let hash = self.hash(&name).ok()?;
        match self.t_walk(start, |c| Ok(self.t_own_prop(c, &name, hash))).ok().flatten()? {
            Prop::Plain(v) if !v.is_nil() => Some(v),
            _ => None,
        }
    }

    /// Whether a role's function is the runtime's own default.
    fn t_default_role(&self, v: &Value) -> bool {
        v.tag() == abi::NATIVE
            && matches!(
                Intrinsic::from_id(v.word().bits as u32),
                Some(Intrinsic::FieldGet | Intrinsic::FieldSet | Intrinsic::FieldDelete | Intrinsic::Instantiate | Intrinsic::Allocate | Intrinsic::Ignore)
            )
    }

    pub(in crate::managed::dynamic) fn t_is_instantiate(&self, v: &Value) -> bool {
        v.tag() == abi::NATIVE && Intrinsic::from_id(v.word().bits as u32) == Some(Intrinsic::Instantiate)
    }

    pub(in crate::managed::dynamic) fn t_is_ignore(&self, v: &Value) -> bool {
        v.tag() == abi::NATIVE && Intrinsic::from_id(v.word().bits as u32) == Some(Intrinsic::Ignore)
    }

    pub(in crate::managed::dynamic) fn t_is_allocate(&self, v: &Value) -> bool {
        v.tag() == abi::NATIVE && Intrinsic::from_id(v.word().bits as u32) == Some(Intrinsic::Allocate)
    }

    /// Invalidate the guard bits every class has cached.
    pub(in crate::managed::dynamic) fn t_changed(&self) {
        let epoch = &self.state().epoch;
        epoch.set(epoch.get().wrapping_add(1).max(1));
    }

    /// What the roles of the holder of `on` change about field access, cached per holder.
    pub(in crate::managed::dynamic) fn t_guard(&self, on: &Value, kind: u32) -> u8 {
        let holder = self.t_holder(on, kind);
        let epoch = self.state().epoch.get();
        match holder.read_table(|t| t.guard) {
            None => 0,
            Some((seen, bits)) if seen == epoch => bits,
            Some(_) => {
                let bits = self.t_scan_guard(&holder);
                holder.adjust_table(|t| t.guard = (epoch, bits));
                bits
            }
        }
    }

    fn t_scan_guard(&self, holder: &Value) -> u8 {
        let mut bits = 0;
        let roles = [
            (Hook::FieldRead, GUARD_READ),
            (Hook::FieldWrite, GUARD_WRITE),
            (Hook::FieldErase, GUARD_ERASE),
            (Hook::Call, GUARD_CALL),
        ];
        for (hook, bit) in roles {
            if let Some(v) = self.t_role(holder, hook) {
                if !self.t_default_role(&v) { bits |= bit; }
            }
        }
        let members = self.t_walk(holder, |c| Ok(c.read_table(|t| t.flags & HAS_MEMBERS != 0).filter(|has| *has).map(drop)));
        if matches!(members, Ok(Some(()))) { bits |= GUARD_MEMBERS; }
        bits
    }

    /// A member among the holders of the roles of `on` named `key`: found through the prototypes of an
    /// object, through the metaclass of a class.
    pub(super) fn t_find_member(&self, on: &Value, kind: u32, key: &Value) -> Res<Option<Value>> {
        let hash = self.hash(key)?;
        let found = if kind == abi::CLASS {
            let meta = self.t_holder(on, kind);
            if meta.table_kind().is_none() { return Ok(None); }
            self.t_walk(&meta, |c| Ok(self.t_own_prop(c, key, hash)))?
        } else {
            self.t_walk_from(on, |c| Ok(self.t_own_prop(c, key, hash)))?
        };
        match found {
            Some(Prop::Plain(member)) if member.table_kind() == Some(abi::OBJECT) => Ok(Some(member)),
            _ => Ok(None),
        }
    }

    /// Whether a member stands for the receiver's own entry, see [`OWN_MEMBER`].
    pub(super) fn own_member(&self, member: &Value) -> bool {
        member.read_table(|t| t.flags & OWN_MEMBER != 0) == Some(true)
    }

    /// The member named `key` and the function of `role`, when the member has that role.
    pub(super) fn t_member_role(&self, on: &Value, kind: u32, key: &Value, role: Hook) -> Res<Option<(Value, Value)>> {
        let Some(member) = self.t_find_member(on, kind, key)? else { return Ok(None) };
        let found = self.hook(&member, role);
        Ok(found.map(|f| (member, f)))
    }

    /// The value of a member that takes priority over the receiver's own entries.
    pub(super) fn t_data_member(&self, on: &Value, kind: u32, key: &Value) -> Res<Option<Value>> {
        let Some(member) = self.t_find_member(on, kind, key)? else { return Ok(None) };
        if self.own_member(&member) {
            if let Raw::Plain(v) | Raw::Locked(_, v) = self.t_raw(on, kind, key)? { return Ok(Some(v)); }
        }
        let (Some(read), true) = (
            self.hook(&member, Hook::MemberRead),
            self.hook(&member, Hook::MemberWrite).is_some() || self.hook(&member, Hook::MemberErase).is_some(),
        ) else { return Ok(None) };
        let owner = self.t_holder(on, kind);
        self.call_value(&read, vec![member, on.clone(), owner]).map(Some)
    }

    /// A field of the metaclass of a class: a function binds the class.
    pub(super) fn t_from_meta(&self, on: &Value, key: &Value) -> Res<Option<Value>> {
        let meta = self.t_holder(on, abi::CLASS);
        if meta.table_kind().is_none() { return Ok(None); }
        let hash = self.hash(key)?;
        match self.t_walk(&meta, |c| Ok(self.t_own_prop(c, key, hash)))? {
            Some(Prop::Plain(v) | Prop::Locked(_, v)) => {
                if v.table_kind() == Some(abi::OBJECT) {
                    if let Some(read) = self.hook(&v, Hook::MemberRead) {
                        return self.call_value(&read, vec![v, on.clone(), meta]).map(Some);
                    }
                }
                if self.t_is_function(&v) { return self.t_bind(&v, on).map(Some); }
                Ok(Some(v))
            }
            Some(Prop::Getset(g)) => self.t_call_getter(on, &g.get).map(Some),
            None => Ok(None),
        }
    }

    /// The class of an object for messages: its own name for a class, its prototype's otherwise.
    pub(in crate::managed::dynamic) fn t_class_label(&self, on: &Value) -> String {
        let kind = on.table_kind().unwrap_or(abi::OBJECT);
        let named = if kind == abi::CLASS { on.clone() } else { self.t_holder(on, kind) };
        named.read_table(|t| t.name.clone())
            .filter(Value::is_text)
            .and_then(|n| self.display(&n, false).ok())
            .unwrap_or_else(|| self.kind_name(on))
    }

    /// Whether the exception being raised is the error of a missing field.
    pub(in crate::managed::dynamic) fn t_pending_is_missing(&self) -> bool {
        let kind = self.pending.get();
        if kind == abi::MISSING_FIELD { return true; }
        if kind != abi::THROWN_VALUE { return false; }
        let Some(name) = self.error_class_name(abi::MISSING_FIELD) else { return false };
        let globals = self.state().globals.clone();
        let Ok(Some(class)) = self.raw_get(&globals, self.constant(name)) else { return false };
        let thrown = self.state().raised.borrow().clone();
        self.instance_of(&thrown, &class).unwrap_or(false)
    }

    /// Note a store into a class: members with write roles and field overrides change what instances do.
    pub(in crate::managed::dynamic) fn t_note_class_store(&self, class: &Value, key: &Value, value: &Value) {
        let member = value.read_table(|t| t.kind == abi::OBJECT && t.flags & OWN_MEMBER == 0) == Some(true)
            && (self.hook(value, Hook::MemberWrite).is_some() || self.hook(value, Hook::MemberErase).is_some());
        if member { class.with_table(|t| t.flags |= HAS_MEMBERS); }
        let named = key.is_text() && [Hook::FieldRead, Hook::FieldWrite, Hook::FieldErase, Hook::Call].iter().any(|h| {
            let index = self.state().module.hooks[*h as usize];
            index != abi::NONE && self.identical(self.constant(index), key)
        });
        if member || named { self.t_changed(); }
        // Lookups that found no such hook are kept without a word about its name.
        if named && class.read_table(|t| t.flags & WATCHED != 0) == Some(true) { table::changed(); }
    }

    /// Whether `class` is `base` or derives from it.
    pub(in crate::managed::dynamic) fn derives_from(&self, class: &Value, base: &Value) -> Res<bool> {
        Ok(self.t_walk(class, |c| Ok(c.same(base).then_some(())))?.is_some())
    }

    /// The setter an assignment would reach on a prototype. NIL means that
    /// the property blocks the write, including a fixed text property.
    pub(super) fn t_inherited_setter(&self, on: &Value, key: &Value) -> Res<Option<Value>> { self.t_setter_behind(on, on, key) }

    /// [`Context::t_inherited_setter`] for `on`, whose own fields and prototype are those of the table `own`.
    pub(super) fn t_setter_behind(&self, on: &Value, own: &Value, key: &Value) -> Res<Option<Value>> {
        let hash = self.hash(key)?;
        if let Some(found) = self.t_walk_from(own, |class| self.t_setter_in(class, key, hash))? { return Ok(found); }
        if !self.rules().has(Rules::PROTOTYPE_FIELD) || on.same(&self.state().globals) || self.t_null_end(own)? { return Ok(None); }
        // What the program added to the kind of `on` comes after its prototypes.
        let Some(kind) = self.t_member_kind(on) else { return Ok(None) };
        for table in self.t_builtin_prototypes(on, kind)?.iter().flatten() {
            if let Some(found) = self.t_setter_in(table, key, hash)? { return Ok(found); }
        }
        Ok(None)
    }

    /// What the field `key` of `class` itself, if there is one, means for an assignment to what inherits from it.
    /// The nearest field decides, also when it permits shadowing. Freezing a prototype blocks writes through its
    /// data properties but leaves the setters of its accessors callable.
    fn t_setter_in(&self, class: &Value, key: &Value, hash: u64) -> Res<Option<Option<Value>>> {
        let Some(own) = self.t_own_named(class, key, hash)? else { return Ok(None) };
        Ok(Some(match own {
            Own::Text(..) | Own::Stored(Prop::Locked(..)) => Some(Value::NIL),
            Own::Stored(Prop::Getset(g)) => Some(g.set),
            Own::Stored(Prop::Plain(_)) => {
                (self.rules().has(Rules::PROTOTYPE_FIELD) && class.read_table(Table::frozen) == Some(true)).then_some(Value::NIL)
            }
        }))
    }

    /// Assign to the field `key` of `on` as `super` does: a setter that `on` has or inherits works on `receiver`,
    /// which gets a field of its own otherwise. NIL is what all values like `receiver` inherit from the library.
    /// False when the field or `receiver` refuses.
    pub(in crate::managed::dynamic) fn t_set_for(&self, on: &Value, key: &Value, value: Value, receiver: &Value) -> Res<bool> {
        let name = self.t_normal(abi::OBJECT, key)?;
        let hash = self.hash(&name)?;
        let fields = self.t_function_fields(on)?;
        let own = fields.as_ref().unwrap_or(on);
        let mut found = self.t_walk(own, |class| self.t_setter_in(class, &name, hash))?;
        if found.is_none() && !self.t_null_end(own)? {
            for table in self.t_added_to(receiver)? {
                found = self.t_setter_in(&table, &name, hash)?;
                if found.is_some() { break; }
            }
        }
        if let Some(set) = found.flatten() {
            if set.is_nil() { return Ok(false); }
            return self.t_call_setter(receiver, &set, value).map(|()| true);
        }
        self.t_put_own(receiver, &name, value)
    }

    pub(super) fn t_has_inherited(&self, on: &Value, key: &Value) -> Res<bool> {
        let hash = self.hash(key)?;
        Ok(self.t_walk_from(on, |class| self.t_own_named(class, key, hash))?.is_some())
    }

    /// A built-in method or property of the receiver's kind. A method is the intrinsic itself, which takes its receiver
    /// first, unless a read that is no call binds it ([`Rules::BINDS_METHODS`]).
    pub(super) fn t_builtin(&self, on: &Value, name: &Value, want: Want) -> Res<Option<Value>> {
        // An object around a primitive has the members of that.
        if let Some(inner) = on.read_table(|t| t.wrapped().filter(|_| t.proto.is_nil()).cloned()).flatten() { return self.t_builtin(&inner, name, want); }
        if let Some(v) = self.t_replaced_member(on, name)? {
            return Ok(if v.is_nil() { None } else if want.presence { Some(Value::NIL) } else { Some(v) });
        }
        let Some(word) = self.t_method_word(on, name)? else { return self.t_extension(on, name, want) };
        if want.presence { return Ok(Some(Value::NIL)); }
        let id = word & !abi::PROPERTY;
        let Some(intrinsic) = Intrinsic::from_id(id) else { return self.raise(abi::MALFORMED) };
        if word & abi::PROPERTY != 0 {
            return self.intrinsic(intrinsic, vec![on.clone()]).map(Some);
        }
        if want.call { return Ok(Some(Value::native_method(id))); }
        if !self.rules().has(Rules::BINDS_METHODS) { return Ok(Some(Value::method_of(self.t_member_kind(on).unwrap_or(abi::ON_LAST), id))); }
        self.t_bind(&Value::plain(Word::native(id)), on).map(Some)
    }

    /// What a program put in the place of how the library goes over all values like `on`, see [`Context::t_replaced`].
    fn t_replaced_member(&self, on: &Value, name: &Value) -> Res<Option<Value>> {
        if self.steps_as_declared() { return Ok(None); }
        let kind = declared::gone_over(on).or_else(|| self.t_steps_over(on).map(declared::steps_of));
        kind.map_or(Ok(None), |kind| self.t_replaced_as(on, kind, name))
    }

    /// The library method of a value without fields of its own, to call with a receiver. Where
    /// fields are keys, a table without keyed entries has none of its own, and nothing it inherits
    /// answers before the library unless the language has prototypes.
    pub(super) fn t_library_method(&self, on: &Value, name: &Value) -> Res<Option<Value>> {
        let rules = self.rules();
        let keys = rules.has(Rules::FIELDS_ARE_KEYS);
        if !abi::compound(on.tag()) || keys && rules.has(Rules::PROTOTYPE_FIELD) || !name.is_text() { return Ok(None); }
        if !on.is_text() && on.read_table(|t| !fielded(t.kind) && (!keys || t.keyless())) != Some(true) { return Ok(None); }
        Ok(self.t_method_word(on, name)?.filter(|word| word & abi::PROPERTY == 0).map(Value::native_method))
    }

    /// The kind whose members `on` has. A class is a function too where functions make objects.
    fn t_member_kind(&self, on: &Value) -> Option<u8> {
        if on.table_kind() == Some(abi::CLASS) && self.rules().has(Rules::PROTOTYPE_FIELD) { return Some(abi::ON_FUNCTION); }
        receiver_kind(on)
    }

    /// What the program added to a built-in kind: a value or an accessor under the name in the table that
    /// the module global `\0builtin<kind>` holds.
    fn t_extension(&self, on: &Value, name: &Value, want: Want) -> Res<Option<Value>> {
        if !self.rules().has(Rules::PROTOTYPE_FIELD) { return Ok(None); }
        let Some(kind) = self.t_member_kind(on) else { return Ok(None) };
        if on.same(&self.state().globals) { return Ok(None); }
        for table in self.t_builtin_prototypes(on, kind)?.into_iter().flatten() {
            let Some(found) = self.raw_get(&table, name)? else {
                let Some(Prop::Getset(g)) = self.t_own_prop(&table, name, self.hash(name)?) else { continue };
                if want.presence || g.get.is_nil() { return Ok(Some(Value::NIL)); }
                return self.t_call_getter(on, &g.get).map(Some);
            };
            let native = found.tag() == abi::NATIVE && !(want.call || want.presence) && self.rules().has(Rules::BINDS_METHODS);
            return if native { self.t_bind(&found, on).map(Some) } else { Ok(Some(found)) };
        }
        Ok(None)
    }

    /// NIL permits the implicit library prototype. An explicit NULL
    /// terminates inheritance even when an intermediate object owns it.
    pub(in crate::managed::dynamic) fn t_null_end(&self, on: &Value) -> Res<bool> {
        match on.read_table(|t| t.proto.tag()) {
            Some(abi::NULL) => Ok(true),
            Some(abi::REF) => Ok(self.t_walk_from(on, |ancestor| {
                Ok(ancestor.read_table(|t| t.proto.tag() == abi::NULL).filter(|x| *x))
            })?.is_some()),
            _ => Ok(false),
        }
    }

    /// The tables of what the program added to the kind of `on`, and to objects, which all kinds
    /// inherit from. An object made without a prototype has none.
    fn t_builtin_prototypes(&self, on: &Value, kind: u8) -> Res<[Option<Value>; 3]> {
        if self.t_null_end(on)? { return Ok([None, None, None]); }
        let globals = self.state().globals.clone();
        if globals.table_kind().is_none() || matches!(kind, abi::ON_NIL | abi::ON_NULL) { return Ok([None, None, None]); }
        let table = |kind| self.t_extension_table(&globals, kind);
        // The iterators over one kind of values have something in common, too.
        let steps = if kind == abi::ON_ITERATOR { self.t_steps_over(on).map(declared::steps_of) } else { None };
        let steps = steps.map_or(Ok(None), table)?;
        Ok([steps, if kind == abi::ON_OBJECT { None } else { table(kind)? }, table(abi::ON_OBJECT)?])
    }

    /// The tables of what the program added to all values like `on`, the nearest first.
    pub(in crate::managed::dynamic) fn t_added_to(&self, on: &Value) -> Res<Vec<Value>> {
        let Some(kind) = receiver_kind(on).filter(|_| self.rules().has(Rules::PROTOTYPE_FIELD)) else { return Ok(Vec::new()) };
        Ok(self.t_builtin_prototypes(on, kind)?.into_iter().flatten().collect())
    }

    fn extension_scope(t: &Table) -> bool {
        t.kind == abi::MAP && t.keys.is_nil() && t.weak == 0
    }

    /// Check the current descriptor even when the name hint is warm.
    /// This read must also work inside the borrowed register fast path.
    pub(super) fn t_cached_extension(&self, globals: &Value, kind: u8) -> Option<(Value, Option<Value>)> {
        let entries = self.state().extensions.borrow();
        let entry = entries.iter().find(|e| e.kind == kind && e.units == self.rules().units())?;
        let current = if entry.at == usize::MAX { None } else {
            globals.read_table(|t| if Self::extension_scope(t) { t.plain_at(entry.at, &entry.name) } else { None }).flatten()
        };
        Some((entry.name.clone(), current))
    }

    /// The caller has already checked the object's own entries. Confirm
    /// that no prototype, builtin or missing-field hook could supply this
    /// name. Never assume a previous negative result on another object.
    pub(super) fn t_plain_name_miss(&self, t: Properties<'_>, name: &Value, hint: &NameHint) -> bool {
        if !self.t_properties_answer_nothing(t) { return false; }
        let Some((slot, key)) = self.t_method_slot(abi::ON_OBJECT, name) else { return false };
        slot.get() == (key, abi::NONE) && self.t_no_added_property(t, hint.hash, |me, k| self.t_same(me, k, name))
    }

    /// Whether the object `t` has neither a prototype of its own nor anything else that answers for a name it lacks.
    pub(super) fn t_answers_nothing(&self, t: &Table) -> bool {
        self.t_properties_answer_nothing(Properties::Table(t))
    }

    pub(super) fn t_properties_answer_nothing(&self, t: Properties<'_>) -> bool {
        let rules = self.rules();
        let inherited = match t {
            Properties::Bare(b, _) => !b.prototype().is_null(),
            Properties::Table(t) => !(t.proto.is_nil() || t.proto.tag() == abi::NULL) || !t.linear.is_empty(),
        };
        !(!t.object() || inherited || !rules.has(Rules::FIELDS_ARE_KEYS) || rules.has(Rules::MISSING_THROWS)
            || rules.has(Rules::FIELD_ROLES) || !rules.has(Rules::PROTOTYPE_FIELD)
            || self.state().module.hooks[Hook::Absent as usize] != abi::NONE
            || (self.state().module.hooks[Hook::GetMissing as usize] != abi::NONE
                && t.lacks() & (1u64 << Hook::GetMissing as u32) == 0))
    }

    /// Whether the program added nothing to all objects under a name of the hash `hash` that `same` accepts, or `t`
    /// does not inherit that. `same` also gets the table that holds the name.
    pub(super) fn t_none_added(&self, t: &Table, hash: u64, same: impl Fn(Handle, &Value) -> bool) -> bool {
        self.t_no_added_property(Properties::Table(t), hash, same)
    }

    pub(super) fn t_no_added_property(&self, t: Properties<'_>, hash: u64, same: impl Fn(Handle, &Value) -> bool) -> bool {
        let null = match t {
            Properties::Bare(b, _) => b.proto_key() == abi::NO_METHODS,
            Properties::Table(t) => t.proto.tag() == abi::NULL,
        };
        null || self.t_kind_lacks(abi::ON_OBJECT, hash, same)
    }

    /// Whether the program added nothing to the built-in kind `kind` alone under a name of the hash `hash` that `same`
    /// accepts, as far as that is known without a lookup.
    pub(super) fn t_kind_lacks(&self, kind: u8, hash: u64, same: impl Fn(Handle, &Value) -> bool) -> bool {
        let rules = self.rules();
        let globals = &self.state().globals;
        let Some((_, Some(table))) = self.t_cached_extension(globals, kind) else {
            return self.t_nothing_added(globals, kind);
        };
        let Some(me) = table.handle() else { return false };
        table.read_table(|ext| {
            matches!(ext.kind, abi::MAP | abi::OBJECT) && layout(ext.kind, rules) == Layout::Hashed
                && ext.keys.is_nil() && ext.weak == 0 && ext.find(hash, |k| same(me, k)).is_none()
        }) == Some(true)
    }

    /// Avoid spelling and allocating the same internal key on each missing
    /// field. Always recheck the active globals table, key and descriptor.
    /// No guest value is held by the hint other than the immutable text.
    pub(super) fn t_extension_table(&self, globals: &Value, kind: u8) -> Res<Option<Value>> {
        if self.t_nothing_added(globals, kind) { return Ok(None); }
        let units = self.rules().units();
        let key = match self.t_cached_extension(globals, kind) {
            Some((_, Some(v))) => return Ok(v.table_kind().map(|_| v)),
            Some((name, None)) => name,
            None => self.new_text(&alloc::format!("\0builtin{kind}"))?,
        };
        if globals.read_table(Self::extension_scope) != Some(true) {
            return Ok(self.raw_get(globals, &key)?.filter(|t| t.table_kind().is_some()));
        }
        let (raw, slot) = self.t_raw_at(globals, abi::MAP, &key)?;
        if let Some(at) = slot {
            globals.adjust_table(|t| t.adopt_key(at, &key));
        }
        // Only the table of the globals counts its changes.
        let none = matches!(raw, Raw::Absent) && globals.read_table(|t| t.scope) == Some(true);
        let entry = ExtensionName {
            kind, units, name: key, at: slot.unwrap_or(usize::MAX), none: if none { table::writes() } else { u32::MAX },
        };
        let mut entries = self.state().extensions.borrow_mut();
        if let Some(old) = entries.iter_mut().find(|e| e.kind == kind) {
            *old = entry;
        } else if entries.len() <= usize::from(abi::ON_LAST) && entries.try_reserve(1).is_ok() {
            entries.push(entry);
        }
        drop(entries);
        Ok(match raw {
            Raw::Plain(v) if v.table_kind().is_some() => Some(v),
            _ => None,
        })
    }

    /// Whether `v` inherits from what the class has in its field for that.
    fn t_inherits_field(&self, v: &Value, class: &Value) -> Res<bool> {
        if v.table_kind().is_none() && !self.t_is_function(v) && (v.tag() != abi::REF || v.is_text()) { return Ok(false); }
        // The library makes the values of some kinds without a class.
        if class.tag() == abi::NATIVE { return Ok(receiver_kind(v).is_some_and(|kind| makes(class) == Some(kind))); }
        let key = self.prototype_name()?;
        let found = self.lookup(class, &key)?;
        let named = found.is_some();
        let proto = found.unwrap_or(Value::NIL);
        if proto.table_kind().is_none() {
            // What the library has to call or construct lacks that field as long as the program does not name it.
            if self.t_is_function(class) || named && class.table_kind() == Some(abi::CLASS) { self.t_no_class(abi::MSG_CLASS_PROTOTYPE, &proto)?; }
            return Ok(false);
        }
        let same = |c: &Value| Ok(c.same(&proto).then_some(()));
        #[cfg(feature = "aot-fiber")]
        if fiber_receiver(v).is_some() {
            let inherits = match self.fiber_own(v) { Some(own) => self.t_walk_from(&own, same)?.is_some(), None => false };
            return Ok(inherits || self.t_is_builtin_prototype(v, &proto)?);
        }
        Ok(v.table_kind().is_some() && self.t_walk_from(v, same)?.is_some() || self.t_is_builtin_prototype(v, &proto)?)
    }

    /// The table of what the program added to values of the kind `kind`, if there is one.
    pub(super) fn t_common(&self, kind: u8) -> Option<Value> {
        let globals = self.state().globals.clone();
        globals.table_kind()?;
        self.t_extension_table(&globals, kind).ok()?
    }

    /// Raise the error `variant` about `what` in a module that words it.
    fn t_no_class(&self, variant: u32, what: &Value) -> Res<()> {
        if !self.words_error(variant) { return Ok(()); }
        let shown = self.display(what, false)?;
        self.raise_with(abi::TYPE, variant, vec![shown])
    }

    /// Whether `proto` is what a value without a prototype of its own inherits from.
    fn t_is_builtin_prototype(&self, v: &Value, proto: &Value) -> Res<bool> {
        let kind = if v.table_kind().is_some() && self.is_callable(v) { Some(abi::ON_FUNCTION) } else { receiver_kind(v) };
        let Some(kind) = kind.filter(|_| v.tag() == abi::NATIVE || v.tag() == abi::REF && !v.is_text()) else { return Ok(false) };
        Ok(self.t_builtin_prototypes(v, kind)?.iter().flatten().any(|t| t.same(proto)))
    }

    pub(super) fn t_method_slot(&self, kind: u8, name: &Value) -> Option<(&Cell<(u32, u32)>, u32)> {
        let (constant, _) = self.name_hint(name)?;
        let key = constant.checked_mul(256)? | u32::from(kind);
        let found = &self.state().module.found;
        Some((found.get((constant as usize ^ usize::from(kind) << 3) % found.len())?, key))
    }

    /// The library method `name` of a value of the kind `kind` that [`own_nothing`] gave, when it was found before.
    /// Only an exact positive library hit precedes extensions. No lookup or callback under Regs::peek.
    pub(super) fn t_cached_method(&self, kind: u8, name: &Value) -> Option<Value> {
        if !self.steps_as_declared() || !self.t_methods_as_declared(kind) || !self.t_methods_as_declared(abi::ON_OBJECT) { return None; }
        let (slot, key) = self.t_method_slot(kind, name)?;
        let (held, id) = slot.get();
        if held != key || id & abi::PROPERTY != 0 { return None; }
        Intrinsic::from_id(id)?;
        Some(Value::native_method(id))
    }

    /// The length of the text `on`, when the library is known to give it under `name`: a text has no
    /// fields, and its library comes before what a program added to its kind.
    pub(super) fn t_text_length(&self, on: &Value, name: &Value) -> Option<Value> {
        if !matches!(on.tag(), abi::TEXT | abi::SHORT) || on.word().aux & abi::TEXT_SYMBOL != 0 { return None; }
        let (slot, key) = self.t_method_slot(abi::ON_TEXT, name)?;
        if slot.get() != (key, Intrinsic::Length as u32 | abi::PROPERTY) { return None; }
        Some(crate::managed::dynamic::library::int_out(self, self.text_units(on) as i64))
    }

    /// How many entries the map or set `on` has, when the library gives that under `name`: one without a name of the
    /// library among its entries and without a prototype finds what its kind has.
    #[cfg(target_pointer_width = "64")]
    pub(super) fn t_size(&self, on: &Value, name: &Value) -> Option<Value> {
        let kind = match on.table_kind()? { abi::MAP => abi::ON_MAP, abi::SET => abi::ON_SET, _ => return None };
        let (slot, key) = self.t_method_slot(kind, name)?;
        if slot.get() != (key, Intrinsic::MapSize as u32 | abi::PROPERTY) || self.rules().has(Rules::FIELD_ROLES) { return None; }
        let token = self.state().library_tokens[usize::from(kind == abi::ON_SET)].get();
        if token == 0 || on.read_table(|t| t.direct.own_native) != Some(token) { self.t_library_token(on)?; }
        Some(crate::managed::dynamic::library::int_out(self, self.length(on).ok()? as i64))
    }
    #[cfg(not(target_pointer_width = "64"))]
    pub(super) fn t_size(&self, _on: &Value, _name: &Value) -> Option<Value> { None }

    pub(super) fn t_method_word(&self, on: &Value, name: &Value) -> Res<Option<u32>> {
        let Some(kind) = self.t_member_kind(on) else { return Ok(None) };
        // What the program put there is found as one of its own.
        if self.t_method_replaced(kind, name)? || self.t_method_replaced(abi::ON_OBJECT, name)? && self.t_method_in(kind, name)?.is_none() { return Ok(None); }
        // The declaration is shared by kind. Whether a value reaches
        // that declaration depends on its current ancestors.
        let inherited = |word: Option<u32>| {
            // Properties of other kinds, such as the length of a list, can be the value's own.
            let inherits = |word| kind == abi::ON_OBJECT
                || (word & abi::PROPERTY == 0 || matches!(kind, abi::ON_MAP | abi::ON_SET)) && on.read_table(|t| !t.proto.is_nil()) == Some(true);
            if self.rules().has(Rules::PROTOTYPE_FIELD) && word.is_some_and(inherits)
                && self.t_null_end(on)? { return Ok(None); }
            Ok(word)
        };
        let slot = self.t_method_slot(kind, name);
        if let Some((slot, key)) = slot {
            let (held, word) = slot.get();
            if held == key { return inherited((word != abi::NONE).then_some(word)); }
        }
        let mut word = self.t_method_in(kind, name)?;
        if word.is_none() && !matches!(kind, abi::ON_OBJECT | abi::ON_NIL) { word = self.t_method_in(abi::ON_OBJECT, name)?; }
        if let Some((slot, key)) = slot { slot.set((key, word.unwrap_or(abi::NONE))); }
        inherited(word)
    }

    pub(super) fn t_method_in(&self, kind: u8, name: &Value) -> Res<Option<u32>> {
        let methods = &self.state().module.methods;
        let lo = methods.partition_point(|m| m.0 < kind);
        let hi = methods.partition_point(|m| m.0 <= kind);
        let Some(run) = methods.get(lo..hi) else { return Ok(None) };
        let (mut low, mut high) = (0, run.len());
        while low < high {
            let mid = low + (high - low) / 2;
            let Some(&(_, constant, word)) = run.get(mid) else { return Ok(None) };
            let probe = self.constant(constant);
            if self.identical(probe, name) { return Ok(Some(word)); }
            if self.text_order(probe, name) == Some(core::cmp::Ordering::Less) { low = mid + 1 } else { high = mid }
        }
        // A name that is a constant would have been among these.
        if text::is_symbol(name) || self.name_hint(name).is_some_and(|(at, _)| (at as usize) < self.state().module.constants.len()) { return Ok(None); }
        Ok(self.text_of(name).and_then(|text| self.state().module.unnamed.find(kind, text.bytes())))
    }

    /// The function a role is spelled as on this value's prototypes.
    pub fn hook(&self, on: &Value, hook: Hook) -> Option<Value> {
        match self.hook_member(on, hook)? {
            Prop::Plain(v) | Prop::Locked(_, v) if !v.is_nil() => Some(v),
            _ => None,
        }
    }

    /// [`Context::hook`], where a getter, what the object has for missing fields, or what the program added to all
    /// values like `on` can give it, too.
    pub(in crate::managed::dynamic) fn role(&self, on: &Value, hook: Hook) -> Res<Option<Value>> {
        // A function keeps its own members apart.
        let fields = on.with_function(|f| f.fields.clone()).filter(|f| !f.is_nil());
        let mut member = self.hook_member(fields.as_ref().unwrap_or(on), hook);
        if member.is_none() {
            let Some(&index) = self.state().module.hooks.get(hook as usize).filter(|&&name| name != abi::NONE) else { return Ok(None) };
            let name = self.constant(index);
            let hash = self.hash(name)?;
            if let Some(given) = self.call_hook(on, Hook::GetMissing, vec![name.clone()])? { return Ok(Some(given)); }
            member = self.t_added_member(on, name, hash)?;
        }
        match member {
            Some(Prop::Plain(v) | Prop::Locked(_, v)) => Ok(Some(v)),
            Some(Prop::Getset(g)) => self.t_call_getter(on, &g.get).map(Some),
            None => Ok(None),
        }
    }

    /// What the program added under `name` to all values like `on`. What the library gives the kind of `on` comes before
    /// what all objects got.
    fn t_added_member(&self, on: &Value, name: &Value, hash: u64) -> Res<Option<Prop>> {
        let inner = on.read_table(|t| t.wrapped().cloned()).flatten();
        let Some(kind) = receiver_kind(inner.as_ref().unwrap_or(on)).filter(|_| self.rules().has(Rules::PROTOTYPE_FIELD)) else { return Ok(None) };
        let kind = if on.table_kind() == Some(abi::CLASS) { abi::ON_FUNCTION } else { kind };
        let [steps, own, common] = self.t_builtin_prototypes(on, kind)?;
        let member = |added: Option<Value>| self.t_own_prop(&added?, name, hash);
        if let Some(found) = member(steps).or_else(|| member(own)) { return Ok(Some(found)); }
        let Some(found) = member(common) else { return Ok(None) };
        Ok((kind == abi::ON_OBJECT || self.t_method_in(kind, name)?.is_none()).then_some(found))
    }

    fn hook_member(&self, on: &Value, hook: Hook) -> Option<Prop> {
        let index = *self.state().module.hooks.get(hook as usize)?;
        if index == abi::NONE { return None; }
        let own = self.rules().has(Rules::PROTOTYPE_FIELD);
        // A list without a table has elements alone.
        if on.plain_kind().is_some() { return None; }
        let holds_none = on.read_table(|t| if own { t.entries_alone() } else { t.proto.is_nil() && t.linear.is_empty() });
        if holds_none.unwrap_or(!own) { return None; }
        let bit = 1u64 << (hook as u32);
        // Every use of a map or set asks, and they mostly inherit from the same one.
        let shared = on.read_table(|t| {
            if !matches!(t.kind, abi::MAP | abi::SET) || t.proto.is_nil() || !t.linear.is_empty() { return None; }
            let seen = &self.state().unhooked[usize::from(t.kind == abi::SET)];
            let lacks = (!own || t.lacks() & bit != 0)
                && seen.try_borrow().is_ok_and(|u| u.lacks & bit != 0 && u.changes == table::changes() && u.proto.same(&t.proto));
            Some((seen, lacks))
        }).flatten();
        if shared.is_some_and(|(_, lacks)| lacks) { return None; }
        let name = self.constant(index);
        let hash = self.hash(name).ok()?;
        let listed = hook == Hook::Iterate && declared::gone_over(on).is_some();
        let own_hook = |class: &Value| {
            if class.read_table(|t| t.lacks() & bit != 0) == Some(true) { return None; }
            let found = self.t_own_prop(class, name, hash);
            match &found {
                None => { class.read_table(|t| t.note_lack(bit)); }
                // That is what the library does by itself.
                Some(Prop::Plain(v)) if listed && class.read_table(|t| t.declares(v)) == Some(true) => return None,
                _ => {}
            }
            found
        };
        if let Some(p) = if own { own_hook(on) } else { None } { return Some(p); }
        let found = self.t_walk_from(on, |class| Ok(own_hook(class))).ok()?;
        if let (None, Some((seen, _))) = (&found, shared) { self.t_note_unhooked(on, seen, bit, hash); }
        found
    }

    /// Remember that nothing `on` inherits from has the hook `bit`, whose name has the hash `name`.
    fn t_note_unhooked(&self, on: &Value, seen: &core::cell::RefCell<Unhooked>, bit: u64, name: u64) {
        let Some(proto) = on.read_table(|t| t.proto.clone()) else { return };
        if !self.t_watch_classes(on, Some(&[name])) { return; }
        let changes = table::changes();
        if changes == u32::MAX { return; }
        let gone = seen.try_borrow_mut().ok().and_then(|mut u| {
            if u.changes == changes && u.proto.same(&proto) { u.lacks |= bit; return None; }
            Some(core::mem::replace(&mut *u, Unhooked { proto, changes, lacks: bit }))
        });
        // It can be the last owner of a prototype.
        drop(gone);
    }

    /// Whether nothing the map or set inherits from can intercept the entry operation `id`: no method in place of that
    /// of the library, and no hook.
    /// Keep the answer for the prototype while nothing it was read from changes.
    #[cfg(target_pointer_width = "64")]
    pub(super) fn t_inherits_library(&self, on: &Value, kind: u32, id: Intrinsic) -> bool {
        if self.rules().has(Rules::FIELD_ROLES) { return false; }
        let seen = &self.state().inherited[usize::from(kind == abi::SET)];
        let known = on.read_table(|t| {
            let u = seen.try_borrow().ok()?;
            (u.changes == table::changes() && !u.proto.is_nil() && u.proto.same(&t.proto)).then_some(u.lacks)
        }).flatten();
        if let Some(lacks) = known { return lacks & entry_method(id) != 0; }
        let receiver = if kind == abi::MAP { abi::ON_MAP } else { abi::ON_SET };
        let mut lacks = u64::MAX;
        // The prototype of all maps can hold the methods of the library themselves.
        let mut look = |t: &Table, k: &Value| {
            if !k.is_text() { return; }
            let Ok(hash) = self.hash(k) else { lacks = 0; return };
            if self.t_names_entry_hook(hash) { lacks = 0; }
            for id in self.t_methods_named(receiver, hash).filter(|&id| entry_method(id) != 0) {
                let own = t.find(hash, |other| other.same(k)).and_then(|at| t.plain_value(at, None));
                if own.map(Value::word) != Some(Value::method_of(receiver, id as u32).word()) { lacks &= !entry_method(id); }
            }
        };
        // Only tables are looked at. What inherits from nothing has no methods of the library.
        let ends = |proto: &Value| proto.is_nil() || proto.table_kind().is_some();
        if on.read_table(|t| ends(&t.proto)) != Some(true) { return false; }
        let named = self.t_walk_from(on, |class| {
            let plain = class.read_table(|t| t.keys.is_nil() && t.properties.is_nil() && t.flags & BOXED == 0 && ends(&t.proto) && {
                t.every_key().for_each(|k| look(t, k));
                true
            }) == Some(true);
            Ok((!plain).then_some(()))
        });
        let (Ok(named), Some(proto)) = (named, on.read_table(|t| t.proto.clone())) else { return false };
        if !self.t_watch_classes(on, None) { return false; }
        if named.is_some() { lacks = 0; }
        let changes = table::changes();
        if changes == u32::MAX { return false; }
        let new = Unhooked { proto, changes, lacks };
        // It can be the last owner of a prototype.
        drop(seen.try_borrow_mut().ok().map(|mut u| core::mem::replace(&mut *u, new)));
        lacks & entry_method(id) != 0
    }

    /// Whether an object is an instance of a class, or of any class of a tuple.
    pub fn instance_of(&self, v: &Value, class: &Value) -> Res<bool> {
        if let Some(role) = self.hook(class, Hook::HasInstance) {
            let args = if self.wants_receiver(&role) { vec![class.clone(), v.clone()] } else { vec![v.clone()] };
            let answer = self.call_value(&role, args)?;
            return self.truthy(&answer);
        }
        let yes = self.t_instance_of(v, class)?;
        self.t_keep_instance(v, class, yes);
        Ok(yes)
    }

    fn t_instance_of(&self, v: &Value, class: &Value) -> Res<bool> {
        if self.rules().has(Rules::PROTOTYPE_FIELD) && !self.is_callable(class) {
            self.t_no_class(if class.table_kind().is_some() { abi::MSG_CLASS_OBJECT } else { abi::MSG_CLASS_VALUE }, class)?;
        }
        #[cfg(feature = "aot-buffer")]
        if let Some(info) = self.typed_info(v) { return self.typed_instance(&info, class); }
        #[cfg(feature = "aot-buffer")]
        if self.bytes_mutable(v) == Some(true) {
            let marker = self.new_text("%buffer")?;
            return Ok(self.lookup(class, &marker)?.is_some_and(|m| !m.is_nil()));
        }
        // A bound function stands for what it calls.
        if let Some(target) = class.with_function(|f| f.target.clone()).filter(|t| !t.is_nil()) { return self.instance_of(v, &target); }
        if self.rules().has(Rules::PROTOTYPE_FIELD) { return self.t_inherits_field(v, class); }
        match class.table_kind() {
            Some(abi::TUPLE) => {
                let mut i = 0;
                while let Some(c) = class.read_table(|t| t.items.get(i).cloned()).flatten() {
                    if self.instance_of(v, &c)? { return Ok(true); }
                    i += 1;
                }
                Ok(false)
            }
            Some(_) if v.table_kind() == Some(abi::CLASS) && self.rules().has(Rules::FIELD_ROLES) => {
                let meta = self.t_holder(v, abi::CLASS);
                if meta.table_kind().is_none() { return Ok(false); }
                Ok(self.t_walk(&meta, |c| Ok(c.same(class).then_some(())))?.is_some())
            }
            Some(_) if v.table_kind().is_some_and(|k| k != abi::CLASS) => {
                Ok(self.t_walk_from(v, |c| Ok(c.same(class).then_some(())))?.is_some())
            }
            _ => Ok(false),
        }
    }

    /// Whether `class`, or its `prototype` field where the language has one, is `proto` or one of its ancestors.
    #[cfg(feature = "aot-buffer")]
    pub(in crate::managed::dynamic) fn instance_in_chain(&self, proto: &Value, class: &Value) -> Res<bool> {
        if proto.table_kind().is_none() { return Ok(false); }
        let mut target = Value::NIL;
        if self.rules().has(Rules::PROTOTYPE_FIELD) {
            let key = self.prototype_name()?;
            target = self.lookup(class, &key)?.unwrap_or(Value::NIL);
        }
        let matches = |c: &Value| c.same(class) || (!target.is_nil() && c.same(&target));
        if matches(proto) { return Ok(true); }
        Ok(self.t_walk_from(proto, |c| Ok(matches(c).then_some(())))?.is_some())
    }

    /// The resolution order of a class with these bases, without the class.
    pub(super) fn t_linearise(&self, bases: &[Value]) -> Res<Vec<Value>> {
        let mut chains = Vec::new();
        for base in bases {
            if base.table_kind().is_none() { return self.detail(abi::TYPE, "a base of a class must be a class"); }
            let chain = self.t_chain(base)?;
            self.push(&mut chains, chain)?;
        }
        if chains.len() == 1 { return Ok(chains.pop().unwrap_or_default()); }
        let order = lumen_common::mro::c3(Value::NIL, bases, &chains, |a: &Value, b: &Value| a.same(b));
        match order {
            Some(mut order) => {
                if !order.is_empty() { order.remove(0); }
                Ok(order)
            }
            None => {
                let names: Vec<String> = bases.iter().map(|b| self.t_class_label(b)).collect();
                let text = alloc::format!("Cannot create a consistent method resolution order (MRO) for bases {}", names.join(", "));
                self.detail(abi::TYPE, &text)
            }
        }
    }

    pub(in crate::managed::dynamic) fn t_new_class(&self, name: Value, bases: &[Value]) -> Res<Value> {
        let none = self.rules().has(Rules::BASES_CONSTRUCT) && matches!(bases, [base] if base.tag() == abi::NULL);
        let bases: &[Value] = if none { &[] } else { bases };
        let mut class = Table::new(abi::CLASS);
        class.name = name;
        if let Some(first) = bases.first() {
            let construct = self.rules().has(Rules::BASES_CONSTRUCT);
            if construct {
                if let Some(base) = bases.iter().find(|base| !self.constructs(base)) {
                    return self.raise_with(abi::NOT_CALLABLE, abi::MSG_CONSTRUCT, vec![self.kind_name(base)]);
                }
            }
            class.proto = first.clone();
            // One base says itself what comes after it, also when it gets another prototype.
            let follows = self.rules().has(Rules::PROTOTYPE_FIELD) && bases.len() == 1 && (construct || first.table_kind().is_some());
            if !follows { class.linear = self.t_linearise(bases)?; }
        }
        self.new_table(class)
    }

    /// `super.name` for `receiver` from a method of `home`. A class receiver that derives from `home`
    /// is searched through its own resolution order and gets no bound functions; a class that is an
    /// instance of `home` is searched through its metaclass.
    pub(in crate::managed::dynamic) fn t_super(&self, receiver: &Value, home: &Value, name: &Value) -> Res<Value> {
        let roles = self.rules().has(Rules::FIELD_ROLES);
        if !roles && self.rules().has(Rules::PROTOTYPE_FIELD) { return self.t_field_for(&self.t_get_prototype(home), name, receiver); }
        let receiver_kind = receiver.table_kind().unwrap_or(abi::OBJECT);
        let mut chain = Vec::new();
        let mut type_form = false;
        let mut owner = Value::NIL;
        if roles && receiver_kind == abi::CLASS {
            let own = self.t_chain(receiver)?;
            if own.iter().any(|c| c.same(home)) {
                chain = own;
                type_form = true;
                owner = receiver.clone();
            } else {
                let meta = self.t_holder(receiver, abi::CLASS);
                if meta.table_kind().is_some() {
                    chain = self.t_chain(&meta)?;
                    owner = meta;
                }
            }
        } else {
            self.t_walk_from(receiver, |c| {
                self.push(&mut chain, c.clone())?;
                Ok(None::<()>)
            })?;
            if roles { owner = self.t_holder(receiver, receiver_kind); }
        }
        let rest = match chain.iter().position(|c| c.same(home)) {
            Some(i) => chain.split_off(i + 1),
            None => {
                let mut own = Vec::new();
                self.t_walk_from(home, |c| {
                    self.push(&mut own, c.clone())?;
                    Ok(None::<()>)
                })?;
                own
            }
        };
        self.t_search(&rest, receiver, name, type_form, owner)
    }

    /// The field `name` of `on` as `super` reads it: what a getter or method found there works on is
    /// `receiver`. NIL is what all values like `receiver` inherit from the library.
    pub(in crate::managed::dynamic) fn t_field_for(&self, on: &Value, name: &Value, receiver: &Value) -> Res<Value> {
        let table = on.table_kind().is_some();
        let chain = match self.t_function_fields(on)? {
            Some(fields) => vec![on.clone(), fields],
            None if table => self.t_chain(on)?,
            None if on.is_nil() && self.rules().has(Rules::PROTOTYPE_FIELD) => {
                return Ok(self.t_builtin(receiver, name, Want::FIELD)?.unwrap_or(Value::NIL));
            }
            None => return self.detail(abi::TYPE, "the parent of the object has no properties"),
        };
        let owner = match self.rules().has(Rules::FIELD_ROLES) {
            true => self.t_holder(receiver, receiver.table_kind().unwrap_or(abi::OBJECT)),
            false => Value::NIL,
        };
        self.t_search(&chain, receiver, name, false, owner)
    }

    /// The first of `classes` with a member `name` gives its value for `receiver`.
    fn t_search(&self, classes: &[Value], receiver: &Value, name: &Value, type_form: bool, owner: Value) -> Res<Value> {
        if let Some(found) = self.t_search_in(classes, receiver, name, type_form, owner)? { return Ok(found); }
        // Both literal and computed names reach the library behind the program's prototypes.
        if let Some(on) = classes.first().filter(|_| self.rules().has(Rules::PROTOTYPE_FIELD) && name.is_text()) {
            let table = on.table_kind().is_some();
            if !table || !self.t_null_end(on)? {
                if let Some(found) = self.t_builtin(if table { receiver } else { on }, name, Want::FIELD)? { return Ok(found); }
            }
        }
        if self.rules().has(Rules::MISSING_THROWS) { self.missing_field(receiver, name) } else { Ok(Value::NIL) }
    }

    fn t_search_in(&self, classes: &[Value], receiver: &Value, name: &Value, type_form: bool, owner: Value) -> Res<Option<Value>> {
        let hash = self.hash(name)?;
        let roles = self.rules().has(Rules::FIELD_ROLES);
        for class in classes {
            match self.t_own_prop(class, name, hash) {
                Some(Prop::Plain(v) | Prop::Locked(_, v)) => {
                    if roles && v.table_kind() == Some(abi::OBJECT) {
                        if let Some(read) = self.hook(&v, Hook::MemberRead) {
                            let given = if type_form { Value::NIL } else { receiver.clone() };
                            return self.call_value(&read, vec![v, given, owner]).map(Some);
                        }
                    }
                    let binds = self.rules().has(Rules::BINDS_METHODS) && !(roles && type_form);
                    return if binds && self.t_is_function(&v) { self.t_bind(&v, receiver).map(Some) } else { Ok(Some(v)) };
                }
                Some(Prop::Getset(g)) => return self.t_call_getter(receiver, &g.get).map(Some),
                None => {}
            }
        }
        Ok(None)
    }

    /// Define the getter or setter of a property.
    pub(in crate::managed::dynamic) fn t_accessor(&self, on: &Value, key: &Value, function: Value, setter: bool) -> Res<()> {
        let (get, set) = if setter { (None, Some(function)) } else { (Some(function), None) };
        self.t_accessors(on, key, get, set)
    }

    /// Convert the key and publish the two halves of one descriptor together.
    pub(in crate::managed::dynamic) fn t_accessors(&self, on: &Value, key: &Value, get: Option<Value>, set: Option<Value>) -> Res<()> {
        if get.is_none() && set.is_none() { return Ok(()); }
        #[cfg(feature = "aot-buffer")]
        if let Some(info) = self.typed_info(on).filter(|v| v.text_indices(self.rules())) {
            return self.t_view_accessor(on, info, key, get, set);
        }
        let fields = self.t_collection_fields(on)?;
        self.t_store_accessors(fields.as_ref().unwrap_or(on), key, get, set, None)
    }

    pub(super) fn t_store_accessors(
        &self, on: &Value, key: &Value, get: Option<Value>, set: Option<Value>, configurable: Option<bool>,
    ) -> Res<()> {
        let Some((kind, locked)) = self.t_shape(on) else { return self.raise(abi::TYPE) };
        if locked { return self.raise(abi::TYPE); }
        let norm = self.t_normal(kind, key)?;
        let (old_get, old_set, old_configurable) = match self.t_raw(on, kind, &norm)? {
            Raw::Text(..) | Raw::Locked(false, _) => return self.raise(abi::TYPE),
            Raw::Getset(g, s, c) => (g, s, c),
            _ => (Value::NIL, Value::NIL, true),
        };
        if !old_configurable && (configurable == Some(true)
            || get.as_ref().is_some_and(|v| !v.same(&old_get))
            || set.as_ref().is_some_and(|v| !v.same(&old_set))) {
            return self.raise(abi::TYPE);
        }
        let (get, set) = (get.unwrap_or(old_get), set.unwrap_or(old_set));
        let prop = Prop::Getset(self.boxed(Getset { get, set, configurable: configurable.unwrap_or(old_configurable) })?);
        self.t_put_descriptor(on, kind, &norm, prop)
    }

    /// Give an object an own property, replacing any accessor, without calling setters or reading prototypes.
    /// A property that is not `enumerable` is skipped by iteration and by the functions that list keys.
    pub(in crate::managed::dynamic) fn t_define(&self, on: &Value, key: &Value, value: Value, enumerable: bool) -> Res<()> {
        let value = if enumerable {
            match self.t_define_step(on, key, value) {
                Ok(()) => return Ok(()),
                Err(v) => v,
            }
        } else { value };
        let Some((kind, locked)) = self.t_shape(on) else {
            return match self.t_function_fields(on)? {
                Some(fields) => self.t_define(&fields, key, value, enumerable),
                None => self.raise(abi::TYPE),
            };
        };
        if locked { return self.raise(abi::TYPE); }
        if matches!(kind, abi::MAP | abi::SET) {
            if let Some(fields) = self.t_collection_fields(on)? { return self.t_define(&fields, key, value, enumerable); }
        }
        let norm = self.t_normal(kind, key)?;
        if !enumerable && super::access::text_positions(kind, self.rules())
            && (norm.tag() == abi::INT || self.t_position_spelling(&norm)?.is_some()) {
            self.t_put_descriptor(on, kind, &norm, Prop::Plain(value))?;
        } else {
            self.t_store(on, kind, &norm, value)?;
        }
        if enumerable && on.read_table(|t| t.hidden.is_empty()) == Some(true) { return Ok(()); }
        self.t_hide(on, &norm, !enumerable)
    }

    /// Whether code of `class` may reach its private members through `on`.
    fn t_reaches(&self, on: &Value, class: &Value, shared: bool) -> Res<bool> {
        if shared && on.table_kind() == Some(abi::CLASS) {
            return Ok(on.same(class) || self.t_walk_from(on, |c| Ok(c.same(class).then_some(())))?.is_some());
        }
        self.instance_of(on, class)
    }

    pub(in crate::managed::dynamic) fn t_get_private(&self, on: &Value, class: &Value, key: &Value, shared: bool) -> Res<Value> {
        if !self.t_reaches(on, class, shared)? { return self.raise_with(abi::TYPE, abi::MSG_PRIVATE_GET, Vec::new()); }
        Ok(self.raw_get(if shared { class } else { on }, key)?.unwrap_or(Value::NIL))
    }

    pub(in crate::managed::dynamic) fn t_set_private(&self, on: &Value, class: &Value, key: &Value, value: Value, shared: bool) -> Res<()> {
        if !self.t_reaches(on, class, shared)? { return self.raise_with(abi::TYPE, abi::MSG_PRIVATE_SET, Vec::new()); }
        self.t_define(if shared { class } else { on }, key, value, false)
    }

    /// Whether iteration and the functions that list keys skip the property `key`.
    pub(in crate::managed::dynamic) fn t_hide(&self, on: &Value, key: &Value, hidden: bool) -> Res<()> {
        let Some((kind, _)) = self.t_shape(on) else { return self.raise(abi::TYPE) };
        let norm = self.t_normal(kind, key)?;
        let norm = self.t_position_name(on, kind, &norm)?.unwrap_or(norm);
        let Some(me) = on.handle() else { return self.raise(abi::TYPE) };
        let (hash, stored) = self.t_hashing(on, &norm)?;
        let key = stored.as_ref().unwrap_or(&norm);
        match on.with_table(|t| t.set_hidden(hash, |k| self.t_same(me, k, key), hidden)) {
            None => self.raise(abi::TYPE),
            Some(false) => self.exhausted(),
            Some(true) => Ok(()),
        }
    }

    /// The prototype a reader sees: a protected value replaces it.
    pub(in crate::managed::dynamic) fn t_get_prototype(&self, on: &Value) -> Value {
        if let Some(shown) = self.hook(on, Hook::Protect) { return shown; }
        #[cfg(feature = "aot-buffer")]
        if let Some(info) = self.typed_info(on) { return info.proto; }
        #[cfg(feature = "aot-fiber")]
        if let Some(own) = self.fiber_own(on) { return self.t_get_prototype(&own); }
        if let Some(kind) = self.t_steps_over(on).filter(|_| self.rules().has(Rules::PROTOTYPE_FIELD)) {
            let table = self.t_extension_table(&self.state().globals.clone(), declared::steps_of(kind));
            return table.ok().flatten().unwrap_or(Value::NIL);
        }
        on.read_table(|t| t.proto.clone()).unwrap_or(Value::NIL)
    }

    /// See [`Intrinsic::InheritsFrom`].
    pub(in crate::managed::dynamic) fn t_inherits_from(&self, on: &Value) -> Res<Value> {
        let kind = match table::receiver_kind(on) {
            Some(abi::ON_TEXT) if text::is_symbol(on) => abi::ON_OBJECT,
            Some(kind @ (abi::ON_TEXT | abi::ON_NUMBER | abi::ON_BOOL | abi::ON_LIST | abi::ON_PROMISE | abi::ON_MAP | abi::ON_SET)) => kind,
            _ => if self.is_callable(on) { abi::ON_FUNCTION } else { abi::ON_OBJECT },
        };
        let own = self.t_get_prototype(on);
        if !own.is_nil() {
            // A part of the library that is called has what calls it in a prototype that no program sees.
            let hidden = kind == abi::ON_FUNCTION && on.table_kind() == Some(abi::OBJECT)
                && own.read_table(|t| t.find(self.hook_name(Hook::Call), |_| true).is_some()) == Some(true);
            if !hidden { return Ok(own); }
        }
        let globals = &self.state().globals;
        if kind != abi::ON_OBJECT {
            if let Some(table) = self.t_extension_table(globals, kind)? { return Ok(table); }
        }
        Ok(self.t_extension_table(globals, abi::ON_OBJECT)?.map_or(Value::NIL, |table| if table.same(on) { Value::NULL } else { table }))
    }

    pub(in crate::managed::dynamic) fn t_set_prototype(&self, on: &Value, proto: Value) -> Res<()> {
        let Some((_, locked)) = self.t_shape(on) else { return self.raise(abi::TYPE) };
        if self.hook(on, Hook::Protect).is_some() { return self.detail(abi::TYPE, "cannot change a protected metatable"); }
        if locked { return self.raise(abi::TYPE); }
        if proto.table_kind().is_some() && self.t_walk(&proto, |c| Ok(c.same(on).then_some(())))?.is_some() {
            return self.raise(abi::TYPE);
        }
        let old = on.with_table(|t| {
            let old = core::mem::replace(&mut t.proto, proto);
            let linear = if t.linear.is_empty() { Vec::new() } else { core::mem::take(&mut t.linear) };
            (old, linear)
        });
        drop(old);
        self.t_changed();
        self.refresh_weak(on)
    }

    /// Recompute which parts of a table are weak after its prototype changed.
    pub fn refresh_weak(&self, on: &Value) -> Res<()> {
        // A prototype without prototypes of its own that is known to lack the hook leaves the table strong.
        let bit = 1u64 << (Hook::Weak as u32);
        let plain = |t: &Table| t.weak == 0 && t.linear.is_empty()
            && t.proto.read_table(|p| p.lacks() & bit != 0 && p.proto.is_nil() && p.linear.is_empty()) == Some(true);
        if !self.rules().has(Rules::PROTOTYPE_FIELD) && on.read_table(plain) == Some(true) { return Ok(()); }
        let mode = match self.hook(on, Hook::Weak) {
            Some(m) if m.is_text() => Some(self.display(&m, false)?),
            _ => None,
        };
        let has = |c: char| mode.as_ref().is_some_and(|m| m.contains(c));
        let bits = (if has('k') { WEAK_KEYS } else { 0 }) | (if has('v') { WEAK_VALUES } else { 0 });
        if on.with_table(|t| t.set_weak(bits)) == Some(false) { return self.exhausted(); }
        Ok(())
    }
}

#[cfg(test)]
mod text_method_tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;

    #[test]
    fn what_is_an_instance_is_kept_by_prototype_until_the_class_names_another_one() {
        use crate::managed::dynamic::table::ExtrasBox;
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::PROTOTYPE_FIELD).with(Rules::TEXT_KEYS);
        with_names(rules, &["prototype"], |ctx| {
            let class = ctx.new_function(7, 0, ExtrasBox::default()).unwrap();
            let [first, second] = [(); 2].map(|()| ctx.new_object_with(abi::OBJECT, &Value::NIL).unwrap());
            let name = ctx.constant(0).clone();
            ctx.set_field(&class, &name, first.clone()).unwrap();
            let on = ctx.new_object_with(abi::OBJECT, &first).unwrap();
            let key = abi::Lookup::instances(class.handle().unwrap() as usize as u64, ctx.state().activations.rule_set()).unwrap();
            let kept = |proto: u64, kind: u32| {
                let all = ctx.state().lookups.borrow();
                all.find(proto, key).filter(|e| e.changes == table::changes() && e.proto == u64::from(kind)).map(|e| e.kind)
            };
            let of_first = || kept(table::proto_key(&first), abi::OBJECT);
            assert!(ctx.instance_of(&on, &class).unwrap());
            assert_eq!(of_first(), Some(abi::LOOKUP_INSTANCE));
            ctx.set_field(&class, &name, second).unwrap();
            assert_eq!(of_first(), None);
            assert!(!ctx.instance_of(&on, &class).unwrap());
            assert_eq!(of_first(), Some(abi::LOOKUP_NO_INSTANCE));
            assert!(!ctx.instance_of(&Value::int(3), &class).unwrap());
            assert_eq!(kept(1, abi::Lookup::PLAIN | Value::int(3).tag()), Some(abi::LOOKUP_NO_INSTANCE));
            ctx.t_set_prototype(&first, ctx.new_object_with(abi::OBJECT, &Value::NIL).unwrap()).unwrap();
            assert_eq!(of_first(), None);
        });
    }

    #[test]
    fn a_function_is_a_base_with_its_fields_where_everything_that_constructs_is_one() {
        use crate::managed::dynamic::table::ExtrasBox;
        let plain = Rules::FIELDS_ARE_KEYS.with(Rules::PROTOTYPE_FIELD).with(Rules::TEXT_KEYS);
        with_names(plain.with(Rules::BASES_CONSTRUCT), &["prototype", "count", "late"], |ctx| {
            let name = |i| ctx.constant(i).clone();
            let base = ctx.new_function(7, 0, ExtrasBox::default()).unwrap();
            ctx.set_field(&base, &name(1), Value::int(3)).unwrap();
            let class = ctx.t_new_class(name(1), &[base.clone()]).unwrap();
            let deeper = ctx.t_new_class(name(1), &[class.clone()]).unwrap();
            assert!(ctx.t_get_prototype(&class).same(&base) && ctx.t_get_prototype(&deeper).same(&class));
            for on in [&class, &deeper] {
                assert_eq!(ctx.field(on, &name(1)).unwrap().as_index(), Some(3));
                assert!(!ctx.has_own(on, &name(1)).unwrap());
            }
            // What the function gets later is there, too, and what a class gets is its own.
            ctx.set_field(&base, &name(2), Value::int(4)).unwrap();
            ctx.set_field(&class, &name(1), Value::int(5)).unwrap();
            assert_eq!(ctx.field(&deeper, &name(2)).unwrap().as_index(), Some(4));
            assert_eq!([&base, &class, &deeper].map(|on| ctx.field(on, &name(1)).unwrap().as_index()), [Some(3), Some(5), Some(5)]);
            assert_eq!(ctx.t_field_for(&base, &name(1), &class).unwrap().as_index(), Some(3));
            // A bound one has no prototype until the program gives it one, and stands for what it calls.
            let bound = ctx.intrinsic(Intrinsic::Bind, vec![base.clone(), Value::NIL, Value::int(1)]).unwrap();
            assert!(ctx.lookup(&bound, &name(0)).unwrap().is_none());
            assert!(ctx.t_new_class(name(1), &[bound.clone()]).is_ok());
            let object = ctx.instantiate(&base).unwrap();
            assert!(ctx.instance_of(&object, &base).unwrap() && ctx.instance_of(&object, &bound).unwrap());
            assert!(ctx.t_get_prototype(&ctx.t_new_class(name(1), &[Value::NULL]).unwrap()).is_nil());
            for other in [Value::NIL, Value::num(5.0), ctx.new_table(Table::new(abi::OBJECT)).unwrap(), Value::plain(Word::native(Intrinsic::Floor as u32))] {
                assert_eq!(ctx.t_new_class(name(1), &[other]).err(), Some(EXCEPTION));
                assert_eq!(ctx.pending.take(), abi::NOT_CALLABLE);
            }
        });
        with_names(plain, &["name"], |ctx| {
            let base = ctx.new_function(7, 0, ExtrasBox::default()).unwrap();
            assert_eq!(ctx.t_new_class(ctx.constant(0).clone(), &[base]).err(), Some(EXCEPTION));
            assert_eq!(ctx.pending.take(), abi::TYPE);
            let any = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            assert!(ctx.t_new_class(ctx.constant(0).clone(), &[any]).is_ok());
        });
    }

    #[test]
    fn what_a_class_inherits_changes_with_the_prototype_of_its_parent() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::PROTOTYPE_FIELD).with(Rules::BASES_CONSTRUCT);
        with_names(rules, &["name"], |ctx| {
            let name = ctx.constant(0);
            let class = |base: &Value| ctx.t_new_class(name.clone(), &[base.clone()]).unwrap();
            let [first, other] = [3, 4].map(|n| {
                let class = ctx.t_new_class(name.clone(), &[]).unwrap();
                ctx.set_field(&class, name, Value::int(n)).unwrap();
                class
            });
            let middle = class(&first);
            let last = class(&middle);
            let read = || ctx.field(&last, name).unwrap().as_index();
            assert_eq!(read(), Some(3));
            ctx.t_set_prototype(&middle, other).unwrap();
            assert_eq!(read(), Some(4));
            let fields = ctx.new_function(7, 0, ExtrasBox::default()).unwrap();
            ctx.set_field(&fields, name, Value::int(5)).unwrap();
            ctx.t_set_prototype(&middle, fields).unwrap();
            assert_eq!(read(), Some(5));
            ctx.t_set_prototype(&middle, Value::NIL).unwrap();
            assert_eq!(read(), None);
        });
    }

    #[test]
    fn a_role_counts_however_it_was_made() {
        use crate::managed::dynamic::image::tests::with_hooks;
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::PROTOTYPE_FIELD);
        with_hooks(rules, &["text"], &[], &[(Hook::HasInstance, 0)], |ctx| {
            let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let on = ctx.new_object_with(abi::OBJECT, &proto).unwrap();
            assert!(ctx.hook(&on, Hook::HasInstance).is_none());
            ctx.t_put_descriptor(&proto, abi::OBJECT, ctx.constant(0), Prop::Locked(false, Value::int(7))).unwrap();
            assert_eq!(ctx.hook(&on, Hook::HasInstance).unwrap().as_index(), Some(7));
            // One that says nothing hides what is behind it.
            ctx.raw_set(&on, ctx.constant(0).clone(), Value::NIL).unwrap();
            assert!(ctx.role(&on, Hook::HasInstance).unwrap().is_some_and(|v| v.is_nil()));
        });
    }

    #[test]
    fn parent_reads_reach_the_same_library_member_after_the_programs_own() {
        use crate::managed::dynamic::image::tests::with_methods;
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::PROTOTYPE_FIELD);
        let methods = [(abi::ON_MAP, 0, abi::PROPERTY | Intrinsic::MapSize as u32)];
        with_methods(rules, &["size"], &methods, |ctx| {
            let name = ctx.constant(0);
            let make = |kind| ctx.new_table(Table::new(kind)).unwrap();
            let (on, home, parent) = (make(abi::MAP), make(abi::OBJECT), make(abi::OBJECT));
            ctx.t_set_prototype(&on, home.clone()).unwrap();
            ctx.t_set_prototype(&home, parent.clone()).unwrap();
            let read = || [ctx.t_super(&on, &home, name), ctx.t_field_for(&parent, name, &on)].map(|v| v.unwrap().as_index());
            assert_eq!(read(), [Some(0); 2]);
            ctx.raw_set(&parent, name.clone(), Value::int(42)).unwrap();
            assert_eq!(read(), [Some(42); 2]);
        });
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn versioned_library_method_checks_weak_receiver_and_each_prototype() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::PROTOTYPE_FIELD);
        with_names(rules, &["fetch"], |ctx| {
            let name = ctx.constant(0);
            let id = Intrinsic::MapGet as u32;
            let (slot, key) = ctx.t_method_slot(abi::ON_MAP, name).unwrap();
            let make = |kind| ctx.new_table(Table::new(kind)).unwrap();
            let on = make(abi::MAP);
            let other = make(abi::MAP);
            let parent = make(abi::OBJECT);
            let root = make(abi::OBJECT);
            ctx.t_set_prototype(&parent, root.clone()).unwrap();
            ctx.t_set_prototype(&on, parent.clone()).unwrap();
            on.with_table(|t| t.weak = WEAK_KEYS);
            ctx.raw_set(&on, other.clone(), Value::num(4.0)).unwrap();
            let owners = on.payload().unwrap().strong();
            let lookup = || ctx.t_library_for_site(0, &on, name);
            slot.set((key, id | abi::PROPERTY));
            assert!(lookup().is_none());
            slot.set((key, id));
            let expected = Value::native_method(id).word();
            assert_eq!(lookup().unwrap().word(), expected);
            assert_eq!(ctx.method_at_site(0, &on, true).unwrap().0.word(), expected);
            assert!(ctx.method_at_site(0, &other, true).is_none());
            assert_eq!(on.payload().unwrap().strong(), owners);
            ctx.raw_set(&root, name.clone(), Value::int(1)).unwrap();
            assert!(ctx.method_at_site(0, &on, true).is_none());
            assert!(lookup().is_none());
            assert!(ctx.t_remove_own(&root, name).unwrap());
            assert_eq!(lookup().unwrap().word(), expected);
            ctx.raw_set(&on, name.clone(), Value::int(2)).unwrap();
            assert!(ctx.method_at_site(0, &on, true).is_none());
            assert!(lookup().is_none());
            assert!(ctx.t_remove_own(&on, name).unwrap());
            assert_eq!(lookup().unwrap().word(), expected);
            ctx.t_set_prototype(&on, Value::NIL).unwrap();
            assert!(ctx.method_at_site(0, &on, true).is_none());
        });
    }

    #[test]
    fn plain_misses_recheck_extensions_and_never_report_property_presence() {
        let rules = Rules::PROTOTYPE_FIELD.with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS);
        with_names(rules, &["optional"], |ctx| {
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let key = ctx.constant(0);
            let name = ctx.new_text("\0builtin9").unwrap();
            ctx.raw_set(&ctx.state().globals, name, proto.clone()).unwrap();
            assert!(ctx.lookup(&on, key).unwrap().is_none());
            assert!(ctx.t_read_site(&on, key).unwrap().0.is_nil());
            assert!(ctx.t_named_entry(&on, key, 0).unwrap().is_nil());
            assert!(ctx.t_read_hinted(&on, key).is_none());
            assert!(!ctx.has_attribute(&on, key).unwrap());
            ctx.raw_set(&proto, key.clone(), Value::int(20)).unwrap();
            assert!(ctx.t_read_site(&on, key).is_none());
            assert!(ctx.t_named_entry(&on, key, 0).is_none());
            assert!(ctx.field(&on, key).unwrap().same(&Value::int(20)));
            assert!(ctx.t_remove_own(&proto, key).unwrap());
            assert!(ctx.t_read_site(&on, key).unwrap().0.is_nil());
            ctx.t_set_prototype(&on, proto).unwrap();
            assert!(ctx.t_read_site(&on, key).is_none());
            ctx.raw_set(&on, key.clone(), Value::int(21)).unwrap();
            assert!(ctx.t_read_site(&on, key).unwrap().0.same(&Value::int(21)));
        });
    }

    #[test]
    fn explicit_null_ancestors_stop_extensions_and_cached_object_methods() {
        use crate::managed::dynamic::image::tests::with_methods;
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::PROTOTYPE_FIELD).with(Rules::TEXT_KEYS);
        let id = Intrinsic::HasOwn as u32;
        with_methods(rules, &["custom", "member"], &[(abi::ON_OBJECT, 1, id)], |ctx| {
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let parent = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let root = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let ext = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let (key, method) = (ctx.constant(0), ctx.constant(1));
            ctx.raw_set(&ctx.state().globals, ctx.new_text("\0builtin9").unwrap(), ext.clone()).unwrap();
            ctx.raw_set(&ext, key.clone(), Value::int(22)).unwrap();
            ctx.t_set_prototype(&on, parent.clone()).unwrap();
            ctx.t_set_prototype(&parent, root.clone()).unwrap();
            for hidden in [false, true, false, true] {
                ctx.t_set_prototype(&root, if hidden { Value::NULL } else { Value::NIL }).unwrap();
                assert_eq!(ctx.t_method_word(&on, method).unwrap(), (!hidden).then_some(id));
                assert_eq!(ctx.field(&on, key).unwrap().as_index(), (!hidden).then_some(22));
                assert_eq!(ctx.t_is_builtin_prototype(&on, &ext).unwrap(), !hidden);
            }
            ctx.raw_set(&parent, key.clone(), Value::int(17)).unwrap();
            assert_eq!(ctx.field(&on, key).unwrap().as_index(), Some(17));
        });
    }

    #[test]
    fn a_value_inherits_from_its_own_prototype_or_from_that_of_its_kind() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::PROTOTYPE_FIELD).with(Rules::TEXT_KEYS);
        with_names(rules, &["x"], |ctx| {
            let table = || ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let (root, lists, functions) = (table(), table(), table());
            for (kind, on) in [(abi::ON_OBJECT, &root), (abi::ON_LIST, &lists), (abi::ON_FUNCTION, &functions)] {
                ctx.raw_set(&ctx.state().globals, ctx.new_text(&format!("\0builtin{kind}")).unwrap(), on.clone()).unwrap();
            }
            let on = table();
            let gives = |v: &Value, proto: &Value| assert!(ctx.t_inherits_from(v).unwrap().same(proto));
            for _ in 0..2 {
                gives(&on, &root);
                gives(&ctx.new_list(abi::LIST, Vec::new()).unwrap(), &lists);
                gives(&Value::native_method(Intrinsic::Floor as u32), &functions);
                gives(&Value::int(1), &root);
                gives(&root, &Value::NULL);
            }
            ctx.t_set_prototype(&on, lists.clone()).unwrap();
            gives(&on, &lists);
            ctx.t_set_prototype(&on, Value::NULL).unwrap();
            gives(&on, &Value::NULL);
        });
    }

    #[test]
    fn an_accessor_that_every_object_inherits_is_found() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::PROTOTYPE_FIELD).with(Rules::TEXT_KEYS);
        with_names(rules, &["given", "other"], |ctx| {
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let ext = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.raw_set(&ctx.state().globals, ctx.new_text("\0builtin9").unwrap(), ext.clone()).unwrap();
            let there = |name: u32| ctx.t_builtin(&on, ctx.constant(name), Want { presence: true, ..Want::FIELD }).unwrap().is_some();
            assert!(!there(0) && !there(1));
            let key = ctx.constant(0).clone();
            let hash = ctx.hash(&key).unwrap();
            let _ = ext.with_table(|t| {
                let pair = Getset { get: Value::NIL, set: Value::NIL, configurable: true };
                t.put(hash, &key, Prop::Getset(alloc::boxed::Box::new(pair)), |k| k.same(&key))
            });
            assert!(there(0) && !there(1));
            // One without a getter reads as nothing.
            assert!(ctx.t_builtin(&on, &key, Want::FIELD).unwrap().unwrap().is_nil());
        });
    }

    #[test]
    fn a_setter_that_every_object_inherits_takes_over_an_assignment() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::PROTOTYPE_FIELD).with(Rules::TEXT_KEYS);
        with_names(rules, &["given", "other"], |ctx| {
            let make = |proto: &Value| ctx.new_object_with(abi::OBJECT, proto).unwrap();
            let ext = make(&Value::NIL);
            let kind = ctx.new_text("\0builtin9").unwrap();
            let key = ctx.constant(0).clone();
            let found = |on: &Value| ctx.t_inherited_setter(on, &key).unwrap().map(|v| v.word());
            let (on, end) = (make(&Value::NIL), make(&Value::plain(Word { tag: abi::NULL, aux: 0, bits: 0 })));
            let below = make(&on);
            assert_eq!(found(&on), None);
            // The step is known until all objects get the name.
            let step = |on: &Value| { let _ = ctx.t_add_known(on, &key, Value::int(1), Some(0)); };
            let known = || ctx.t_add_step(&make(&Value::NIL), &key, Value::int(1), None).is_ok();
            assert!((0..200).any(|_| { step(&make(&Value::NIL)); known() }));
            ctx.raw_set(&ctx.state().globals, kind, ext.clone()).unwrap();
            assert!(!known());
            assert!((0..200).any(|_| { step(&make(&Value::NIL)); known() }));

            let hash = ctx.hash(&key).unwrap();
            let pair = Getset { get: Value::NIL, set: Value::int(3), configurable: true };
            let _ = ext.with_entry(|| Some(hash), |t| t.put(hash, &key, Prop::Getset(alloc::boxed::Box::new(pair)), |k| k.same(&key)));
            assert!(!known());
            assert!(ctx.t_add_known(&make(&Value::NIL), &key, Value::int(1), None).is_err());
            assert_eq!((found(&on), found(&below), found(&end)), (Some(Word::int(3)), Some(Word::int(3)), None));
            // The nearest one counts.
            ctx.raw_set(&on, key.clone(), Value::int(1)).unwrap();
            assert_eq!(found(&below), None);
        });
    }

    #[test]
    fn extension_keys_recheck_plain_globals_after_replacement_and_deletion() {
        let rules = Rules::PROTOTYPE_FIELD.with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS);
        with_names(rules, &[], |ctx| {
            let globals = &ctx.state().globals;
            let name = ctx.new_text("\0builtin9").unwrap();
            let a = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let b = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let lookup = || ctx.t_extension_table(globals, abi::ON_OBJECT).unwrap();
            assert!(lookup().is_none());
            ctx.raw_set(globals, name.clone(), a.clone()).unwrap();
            assert!(lookup().unwrap().same(&a));
            assert!(lookup().unwrap().same(&a));
            let (at, key) = {
                let names = ctx.state().extensions.borrow();
                assert_eq!(names.len(), 1);
                (names[0].at, names[0].name.clone())
            };
            assert!(globals.replace_plain_at(at, &key, b.clone()).is_ok());
            assert!(lookup().unwrap().same(&b));
            assert!(ctx.t_remove_own(globals, &name).unwrap());
            ctx.raw_set(globals, ctx.new_text("a different key").unwrap(), a).unwrap();
            assert!(lookup().is_none());
            ctx.raw_set(globals, name, b.clone()).unwrap();
            assert!(lookup().unwrap().same(&b));
            assert_eq!(ctx.state().extensions.borrow().len(), 1);
        });
    }

    #[test]
    fn a_hook_that_a_prototype_gets_later_is_found_by_maps_that_had_none() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS).with(Rules::PROTOTYPE_FIELD);
        crate::managed::dynamic::image::tests::with_hooks(rules, &["contains"], &[], &[(Hook::Contains, 0)], |ctx| {
            let made = |kind: u32, proto: &Value| {
                let mut t = Table::new(kind);
                t.proto = proto.clone();
                ctx.new_table(t).unwrap()
            };
            let (first, second) = (ctx.new_table(Table::new(abi::OBJECT)).unwrap(), ctx.new_table(Table::new(abi::OBJECT)).unwrap());
            for kind in [abi::MAP, abi::SET] {
                for _ in 0..3 { assert!(ctx.hook(&made(kind, &first), Hook::Contains).is_none()); }
            }
            ctx.raw_set(&second, ctx.constant(0).clone(), Value::int(4)).unwrap();
            for kind in [abi::MAP, abi::SET] {
                let found = |proto: &Value| ctx.hook(&made(kind, proto), Hook::Contains).map(|v| v.word());
                assert_eq!((found(&second), found(&first)), (Some(Word::int(4)), None));
            }
            ctx.raw_set(&first, ctx.constant(0).clone(), Value::int(3)).unwrap();
            for kind in [abi::MAP, abi::SET] {
                assert_eq!(ctx.hook(&made(kind, &first), Hook::Contains).map(|v| v.word()), Some(Word::int(3)));
            }
        });
    }

    #[test]
    fn text_unit_lookup_needs_a_current_constant_and_library_method() {
        with_names(Rules::PROTOTYPE_FIELD, &["readUnit"], |ctx| {
            let name = ctx.constant(0);
            let short = ctx.new_text("ab").unwrap();
            let long = ctx.new_text("abcdefgh").unwrap();
            let id = Intrinsic::TextUnitAt as u32;
            let (slot, key) = ctx.t_method_slot(abi::ON_TEXT, name).unwrap();
            let read = |v: &Value| ctx.t_read_called(None, v, name).map(|v| v.word());
            assert_eq!(read(&short), None);
            for entry in [(key ^ 1, id), (key, abi::NONE), (key, id | abi::PROPERTY), (key, abi::BOUND_NATIVE)] {
                slot.set(entry);
                assert_eq!(read(&long), None);
            }
            slot.set((key, id));
            let mut expected = Word::native(id);
            expected.bits |= abi::NATIVE_METHOD;
            assert_eq!(read(&short), Some(expected));
            assert_eq!(read(&long), Some(expected));
            assert_eq!(read(&Value::int(42)), None);
            assert_eq!(read(&text::to_symbol(ctx, core::slice::from_ref(&short)).unwrap()), None);
            assert!(ctx.t_read_called(None, &short, &ctx.new_text("readUnit").unwrap()).is_none());
            with_names(Rules::PROTOTYPE_FIELD, &["readUnit"], |other| {
                assert!(other.t_read_called(None, &short, other.constant(0)).is_none());
            });
        });
    }
}
