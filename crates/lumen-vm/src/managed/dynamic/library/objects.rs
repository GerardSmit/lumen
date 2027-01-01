use super::*;
use super::maps::pairs;

/// Construct `class` with the arguments `items`, for the class `target` when that is another one.
pub(in crate::managed::dynamic) fn construct_list(ctx: &Context, class: Value, items: Vec<Value>, target: Option<&Value>) -> Res<Value> {
    let target = target.filter(|t| !t.is_empty() && !t.same(&class));
    let (parent, items) = ctx.bound_constructor(class, items)?;
    if let Some(target) = target {
        // For another class it makes an object, whatever the argument is.
        let converts = Value::plain(Word::native(Intrinsic::ObjectOf as u32));
        if parent.table_kind().is_some() && ctx.hook(&parent, Hook::Construct).is_some_and(|hook| hook.same(&converts)) {
            return ctx.instance_with(target, &ctx.given_prototype(target)?.unwrap_or(Value::NIL));
        }
        if let Some(made) = ctx.construct_for(&parent, &items, target)? { return Ok(made); }
    }
    let made = ctx.construct_value(&parent, items)?;
    // What was made for another class than the one that made it.
    if let Some(target) = target {
        let proto = ctx.field(target, &ctx.new_text("prototype")?)?;
        #[cfg(feature = "aot-buffer")]
        if !proto.is_empty() && ctx.typed_inherit(&made, &proto) { return Ok(made); }
        #[cfg(feature = "aot-fiber")]
        if !proto.is_empty() && ctx.fiber_inherit(&made, &proto)? { return Ok(made); }
        if !proto.is_empty() { ctx.t_set_prototype(&made, proto)?; }
    }
    Ok(made)
}

#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg(feature = "aot-lib-objects")]
#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    let subject = arg(args, 0);
    match id {
        I::GetMetatable => {
            if args.is_empty() { return ctx.bad_argument(1, "value", None); }
            if subject.is_text() && strict_calls(ctx) {
                let meta = ctx.new_table(Table::new(abi::MAP))?;
                let library = ctx.raw_get(&ctx.state().globals.clone(), &ctx.new_text("string")?)?.unwrap_or(Value::NIL);
                ctx.set(&meta, ctx.new_text("__index")?, library)?;
                return Ok(meta);
            }
            Ok(unhole(ctx.t_get_prototype(&subject)))
        }
        I::InheritsFrom => {
            if subject.is_empty() { return ctx.raise_with(abi::TYPE, abi::MSG_NO_OBJECT, Vec::new()); }
            ctx.t_inherits_from(&subject)
        }
        I::SetMetatable => {
            if strict_calls(ctx) && subject.table_kind().is_none() { return ctx.bad_argument(1, "table", args.first()); }
            ctx.t_set_prototype(&subject, arg(args, 1))?;
            Ok(subject)
        }
        I::RawGet => Ok(ctx.raw_get(&subject, &arg(args, 1))?.map_or(Value::NIL, unhole)),
        I::RawSet => {
            ctx.raw_set(&subject, arg(args, 1), arg(args, 2))?;
            Ok(subject)
        }
        I::RawEqual => Ok(Value::bool(ctx.identical(&subject, &arg(args, 1)))),
        I::RawLength => {
            if is_keyed(ctx, &subject) { return Ok(int_out(ctx, border(ctx, &subject)? as i64)); }
            let own = read_items(&subject, <[Value]>::len);
            match own {
                Some(n) => Ok(int_out(ctx, n as i64)),
                None if subject.is_text() => Ok(int_out(ctx, ctx.text_units(&subject) as i64)),
                None => Ok(int_out(ctx, ctx.length(&subject)? as i64)),
            }
        }
        I::Freeze => {
            freeze(ctx.t_function_fields(&subject)?.as_ref().unwrap_or(&subject));
            Ok(subject)
        }
        I::IsFrozen => {
            let fixed = ctx.rules().has(Rules::PRIMITIVE_KEYS) && is_primitive(ctx, &subject);
            Ok(Value::bool(fixed || is_frozen(&subject)))
        }
        I::ObjectKeys => sequence(ctx, own_items(ctx, &subject, 1)?),
        I::UniqueKey => {
            let n = ctx.state().unique.get() + 1;
            ctx.state().unique.set(n);
            let key = if subject.is_nil() { alloc::format!("\0sym{n}") } else {
                alloc::format!("\0sym{n}\u{1}{}", ctx.display(&subject, false)?)
            };
            ctx.intrinsic(Intrinsic::ToSymbol, vec![ctx.new_text(&key)?])
        }
        I::SymbolDescription => {
            let Some(text) = ctx.text_of(&subject) else { return Ok(Value::NIL) };
            let Some(s) = text.str().or_else(|| core::str::from_utf8(text.bytes()).ok()) else { return Ok(Value::NIL) };
            if let Some(rest) = s.strip_prefix("\0for:") { return ctx.new_text(rest); }
            match (s.strip_prefix("\0sym"), s.split_once('\u{1}')) {
                (Some(_), Some((_, d))) => ctx.new_text(d),
                (Some(_), None) => Ok(Value::NIL),
                _ if super::super::text::is_symbol(&subject) => ctx.new_text(s),
                _ => Ok(Value::NIL),
            }
        }
        I::SymbolKeys => {
            #[cfg(feature = "aot-buffer")]
            let subject = ctx.typed_fields(&subject).unwrap_or(subject);
            let mut keys = ctx.t_field_keys(&subject, true)?;
            keys.retain(super::super::text::is_symbol);
            sequence(ctx, keys)
        }
        I::OwnKeys if tableless(ctx, &subject) => sequence(ctx, own_items(ctx, &subject, 1)?),
        I::OwnKeys => sequence(ctx, ctx.every_key(&subject)?.into_iter().filter(|k| !super::super::text::is_symbol(k)).collect()),
        I::AllKeys => all_keys(ctx, &subject, args.get(1)),
        I::ConstructList => {
            let items = snapshot(ctx, &arg(args, 1))?;
            construct_list(ctx, subject, items, args.get(2))
        }
        I::Globals => Ok(ctx.state().globals.clone()),
        I::WatchMember => {
            ctx.watch_member(&subject, &arg(args, 1))?;
            Ok(Value::NIL)
        }
        I::WatchMethods => {
            ctx.watch_methods(&subject, &arg(args, 1))?;
            Ok(Value::NIL)
        }
        I::Unavailable => ctx.raise(UNSUPPORTED),
        I::ToPrimitive => {
            let hint = ctx.display(&arg(args, 1), false)?;
            if arg(args, 2).as_bool() != Some(true) { return Ok(ctx.primitive(&subject, &hint)?.unwrap_or(subject)); }
            match ctx.ordinary_primitive(&subject, &hint)? { Some(given) => Ok(given), None => ctx.library_text(&subject) }
        }
        I::KindLabel => Ok(ctx.kind_label(&subject, arg(args, 1).as_bool() == Some(true)).unwrap_or(Value::NIL)),
        I::OnlyConstructs => ctx.raise_with(abi::NOT_CALLABLE, abi::MSG_ONLY_CONSTRUCTS, Vec::new()),
        I::ObjectValues => sequence(ctx, own_items(ctx, &subject, 0)?),
        I::ObjectEntries => sequence(ctx, own_items(ctx, &subject, 2)?),
        I::DefineProperty => {
            ctx.t_define_property(&subject, &arg(args, 1), &arg(args, 2))?;
            Ok(subject)
        }
        I::ShareElement => {
            let cell = arg(args, 2);
            let get = ctx.bound_native(I::CellGet, alloc::vec![cell.clone()])?;
            let set = ctx.bound_native(I::ShareStore, alloc::vec![cell])?;
            ctx.t_accessors(&subject, &arg(args, 1), Some(get), Some(set))?;
            Ok(subject)
        }
        I::ShareStore => {
            ctx.write_cell(&subject, arg(args, 2))?;
            Ok(Value::NIL)
        }
        I::HasGlobal => {
            let globals = ctx.state().globals.clone();
            Ok(Value::bool(match ctx.raw_get(&globals, &subject)? {
                Some(v) => v.tag() != abi::HOLE,
                None => ctx.has_own(&globals, &subject)?,
            }))
        }
        I::GetOwn => get_own(ctx, &subject, &arg(args, 1)),
        I::SetOwn => set_own(ctx, &subject, &arg(args, 1), arg(args, 2)),
        I::AddOwn => add_own(ctx, &subject, &arg(args, 1), arg(args, 2)),
        I::OwnName => {
            let n = ctx.state().unique.get() + 1;
            ctx.state().unique.set(n);
            let text = ctx.display(&subject, false)?;
            let start = core::str::from_utf8(abi::OWN_NAME).unwrap_or_default();
            ctx.new_spelled(&alloc::format!("{start}{text}\u{1}{n}"))
        }
        I::ToObject => {
            if subject.is_empty() { return ctx.raise_with(abi::TYPE, abi::MSG_NO_OBJECT, Vec::new()); }
            if !tableless(ctx, &subject) || !is_primitive(ctx, &subject) { return Ok(subject); }
            ctx.new_table(Table::wrapper(arg(args, 1), subject))
        }
        I::ObjectOf => if subject.is_empty() { ctx.new_object_with(abi::OBJECT, &Value::NIL) } else { call(ctx, I::ToObject, &[subject]) },
        I::IsClosing => Ok(Value::bool(subject.tag() == abi::HOLE)),
        I::OwnEntry => match ctx.t_own_entry(&subject, &arg(args, 1))? {
            Some(items) => sequence(ctx, items),
            None => Ok(Value::NIL),
        },
        I::NameFunction => {
            let label = ctx.new_text("name")?;
            let name = super::function_name(ctx, &subject)?;
            let unnamed = name.is_nil() || ctx.text_of(&name).is_some_and(|t| t.bytes().is_empty());
            if unnamed && !ctx.has_own(&subject, &label)? {
                let key = arg(args, 1);
                let shown = match super::super::text::is_symbol(&key) {
                    true => match ctx.intrinsic(Intrinsic::SymbolDescription, vec![key])? {
                        text if text.is_nil() => text,
                        text => ctx.new_text(&alloc::format!("[{}]", ctx.display(&text, false)?))?,
                    },
                    false => key,
                };
                if !shown.is_nil() { ctx.t_define(&subject, &label, shown, false)?; }
            }
            Ok(subject)
        }
        I::DeclareFunction => {
            ctx.raw_set(&ctx.state().globals.clone(), subject, arg(args, 1))?;
            Ok(Value::NIL)
        }
        I::GetFieldFor => {
            let key = ctx.intrinsic(Intrinsic::ToKey, vec![arg(args, 1)])?;
            ctx.t_field_for(&subject, &key, &arg(args, 2))
        }
        I::CopyProperties => {
            ctx.t_copy_properties(&subject, &arg(args, 1), Some(args.get(2..).unwrap_or_default()))?;
            Ok(subject)
        }
        I::ObjectAssign => {
            for source in args.iter().skip(1).filter(|s| !s.is_empty()) {
                let named = ctx.rules().has(Rules::TEXT_KEYS) && ctx.rules().has(Rules::FIELDS_ARE_KEYS);
                #[cfg(feature = "aot-buffer")]
                let named = named || ctx.typed_info(source).is_some_and(|v| v.text_indices(ctx.rules()));
                if named {
                    ctx.t_copy_properties(&subject, source, None)?;
                } else {
                    for (k, v) in pairs(ctx, source)? { ctx.set(&subject, k, v)?; }
                }
            }
            Ok(subject)
        }
        I::ObjectCreate => {
            ctx.can_be_inherited(&subject)?;
            let object = ctx.new_object_with(abi::OBJECT, &subject)?;
            if let Some(props) = opt(args, 1) {
                for (name, property) in pairs(ctx, props)? { call(ctx, I::DefineProperty, &[object.clone(), name, property])?; }
            }
            Ok(object)
        }
        I::HasOwn => owns(ctx, &subject, &arg(args, 1)).map(Value::bool),
        I::IsList => Ok(Value::bool(subject.table_kind() == Some(abi::LIST))),
        I::ClassIsInstance => {
            if args.is_empty() { return ctx.missing_argument(1, "value"); }
            let class = arg(args, 1);
            if args.len() < 2 { return ctx.missing_argument(2, "class"); }
            if class.table_kind() != Some(abi::CLASS) { return ctx.bad_argument(2, "class", Some(&class)); }
            instance(ctx, &subject, &class).map(Value::bool)
        }
        I::ClassInit => {
            if args.len() < 2 { return ctx.detail(abi::TYPE, "must be called with 2 arguments"); }
            let source = arg(args, 1);
            let key = ctx.new_text("\0props")?;
            let names = match ctx.lookup(&subject, &key)? {
                Some(n) => ctx.display(&n, false)?,
                None => String::new(),
            };
            for name in names.split(',').filter(|n| !n.is_empty()) {
                let field = ctx.new_text(name)?;
                if source.table_kind().is_none() {
                    return ctx.raise_with(abi::TYPE, abi::MSG_INDEX, alloc::vec![ctx.kind_name(&source), String::from(name)]);
                }
                let value = ctx.get(&source, &field)?;
                if !value.is_nil() { ctx.set_field(&subject, &field, value)?; }
            }
            Ok(Value::NIL)
        }
        I::ClassOf => {
            if args.is_empty() { return ctx.missing_argument(1, "value"); }
            let proto = prototype(&subject);
            let is_instance = subject.table_kind() == Some(abi::OBJECT) && proto.table_kind() == Some(abi::CLASS);
            Ok(if is_instance { proto } else { Value::NIL })
        }
        I::IsInstance => instance(ctx, &subject, &arg(args, 1)).map(Value::bool),
        I::IsSubclass => subclass(ctx, &subject, &arg(args, 1)).map(Value::bool),
        I::IsCallable => Ok(Value::bool(ctx.is_callable(&subject))),
        I::GetAttribute => {
            let name = arg(args, 1);
            match args.get(2) {
                Some(default) => Ok(ctx.lookup(&subject, &name)?.map_or_else(|| default.clone(), unhole)),
                None => ctx.field(&subject, &name),
            }
        }
        I::SetAttribute => {
            ctx.set_field(&subject, &arg(args, 1), arg(args, 2))?;
            Ok(Value::NIL)
        }
        I::TrySetAttribute if args.len() > 3 => ctx.t_set_for(&subject, &arg(args, 1), arg(args, 2), &arg(args, 3)).map(Value::bool),
        I::TrySetAttribute => {
            if ctx.write_refused(&subject, &arg(args, 1))? { return Ok(Value::bool(false)); }
            ctx.set_field(&subject, &arg(args, 1), arg(args, 2))?;
            Ok(Value::bool(true))
        }
        I::HasAttribute if tableless(ctx, &subject) && is_primitive(ctx, &subject) => {
            let shown = |v: &Value| ctx.display_plain(v, false).unwrap_or_default();
            ctx.raise_with(abi::TYPE, abi::MSG_PRESENCE, alloc::vec![shown(&arg(args, 1)), shown(&subject)])
        }
        I::HasAttribute => Ok(Value::bool(ctx.has_attribute(&subject, &arg(args, 1))?)),
        I::DeleteAttribute => {
            if ctx.rules().has(Rules::DELETE_RESULT) {
                return ctx.t_delete_with(&subject, &arg(args, 1), false).map(Value::bool);
            }
            if !ctx.remove_property(&subject, &arg(args, 1))? && ctx.rules().has(Rules::MISSING_THROWS) {
                return ctx.raise(MISSING);
            }
            Ok(Value::NIL)
        }
        I::Identity => Ok(int_out(ctx, match subject.handle() {
            Some(h) => h as usize as i64,
            None => subject.word().bits as i64,
        })),
        I::Hash => Ok(int_out(ctx, ctx.hash(&subject)? as i64)),
        I::Select => select(ctx, args),
        I::HeapKilobytes => Ok(Value::num(ctx.live_kilobytes())),
        I::NewProxy => {
            let share = arg(args, 0);
            let proto = if share.table_kind().is_some() {
                prototype(&share)
            } else if ctx.truthy(&share)? {
                ctx.new_table(Table::new(abi::MAP))?
            } else {
                Value::NIL
            };
            let proxy = ctx.new_object_with(abi::OBJECT, &proto)?;
            proxy.with_table(|t| t.opaque = true);
            Ok(proxy)
        }
        I::Collect => {
            let status = ctx.poll();
            if status != OK { return Err(status); }
            let wants_count = args.first().is_some_and(|v| v.is_text() && ctx.display(v, false).is_ok_and(|s| s == "count"));
            Ok(if wants_count { Value::num(ctx.live_kilobytes()) } else { int_out(ctx, 0) })
        }
        _ => ctx.raise(UNSUPPORTED),
    }
}

/// Whether the language gives a value that has no table own keys all the same.
fn tableless(ctx: &Context, v: &Value) -> bool {
    if v.table_kind().is_some() || !ctx.rules().has(Rules::PRIMITIVE_KEYS) { return false; }
    #[cfg(feature = "aot-buffer")]
    if ctx.typed_info(v).is_some() { return false; }
    true
}

/// The own keys that enumeration sees of a value (`mode` 1), the values under them (0) or both (2).
fn own_items(ctx: &Context, v: &Value, mode: u32) -> Res<Vec<Value>> {
    if mode == 1 { return own_names(ctx, v).map(|(names, _)| names); }
    if mode == 0 {
        if let Some(values) = ctx.t_project_fields(v, |_, v| v.clone()) { return values; }
    } else if let Some(fields) = ctx.t_plain_fields(v) {
        let fields = fields?;
        let mut out = Vec::new();
        reserve(ctx, &mut out, fields.len())?;
        for (key, value) in fields { out.push(ctx.t_whole_pair(key, value)?); }
        return Ok(out);
    }
    other_items(ctx, v, mode)
}

/// The own names of a value, and whether they are surely distinct. An object has every field once. An arbitrary
/// iterator can repeat a key.
fn own_names(ctx: &Context, v: &Value) -> Res<(Vec<Value>, bool)> {
    match ctx.t_project_fields(v, |k, _| k.clone()) {
        Some(names) => Ok((names?, true)),
        None => Ok((other_items(ctx, v, 1)?, ctx.t_iterates_fields(v))),
    }
}

/// Finds keys in a list that only grows. Many texts are found by their hash.
#[derive(Default)]
struct Listed {
    texts: Option<Value>,
    entered: usize,
}

impl Listed {
    /// Fewer keys are compared one by one.
    const MANY: usize = 16;

    fn has(&mut self, ctx: &Context, keys: &[Value], key: &Value) -> Res<bool> {
        if keys.len() < Self::MANY || !key.is_text() { return Ok(keys.iter().any(|k| ctx.identical(k, key))); }
        let texts = match &self.texts {
            Some(texts) => texts.clone(),
            None => self.texts.insert(ctx.new_table(Table::new(abi::SET))?).clone(),
        };
        for k in keys[self.entered..].iter().filter(|k| k.is_text()) { ctx.raw_set(&texts, k.clone(), Value::bool(true))?; }
        self.entered = keys.len();
        Ok(ctx.raw_get(&texts, key)?.is_some())
    }
}

fn other_items(ctx: &Context, v: &Value, mode: u32) -> Res<Vec<Value>> {
    let item = |key: Value, value: Value| -> Res<Value> {
        match mode {
            0 => Ok(value),
            1 => Ok(key),
            _ => sequence(ctx, alloc::vec![key, value]),
        }
    };
    if !tableless(ctx, v) {
        let names = ctx.t_list_names(v, false)?;
        let mut out = drain(ctx, &ctx.iterate_own(v, if names.is_some() && mode == 0 { 1 } else { mode })?)?;
        if names.is_some() && mode == 0 {
            // Iterating over the values of a list does not tell a hole.
            for key in &mut out { *key = ctx.get(v, key)?; }
        }
        for key in names.unwrap_or_default() {
            let value = if mode == 1 { Value::NIL } else { ctx.field(v, &key)? };
            ctx.push(&mut out, item(key, value)?)?;
        }
        return Ok(out);
    }
    if v.is_empty() { return ctx.raise_with(abi::TYPE, abi::MSG_NO_OBJECT, Vec::new()); }
    let mut out = Vec::new();
    if is_plain_text(v) {
        let units = ctx.text_units(v);
        reserve(ctx, &mut out, units)?;
        for i in 0..units {
            let key = if mode == 0 { Value::NIL } else { ctx.new_text(&alloc::format!("{i}"))? };
            let value = if mode == 1 { Value::NIL } else { ctx.text_at(v, i)? };
            out.push(item(key, value)?);
        }
        return Ok(out);
    }
    let fields = v.with_function(|f| f.fields.clone()).filter(|f| f.table_kind().is_some());
    let Some(fields) = fields else { return Ok(out) };
    for key in drain(ctx, &ctx.iterate_own(&fields, 1)?)? {
        if ctx.text_of(&key).is_some_and(|t| t.bytes() == b"prototype") { continue; }
        let value = if mode == 1 { Value::NIL } else { ctx.field(v, &key)? };
        ctx.push(&mut out, item(key, value)?)?;
    }
    Ok(out)
}

/// Whether a value has an own key that no table of it holds: a position or the length of a text,
/// the length of a list, the length or name of a function.
pub(in crate::managed::dynamic) fn implied_key(ctx: &Context, v: &Value, key: &Value) -> Res<bool> {
    if v.is_empty() { return ctx.raise_with(abi::TYPE, abi::MSG_NO_OBJECT, Vec::new()); }
    if is_plain_text(v) {
        let name = ctx.t_normal(abi::OBJECT, key)?;
        return Ok(ctx.t_text_property(v, &name)?.is_some());
    }
    let function = v.tag() == abi::NATIVE || v.with_function(|_| ()).is_some();
    if !(function || v.table_kind() == Some(abi::LIST)) || super::super::text::is_symbol(key) { return Ok(false); }
    let shown = ctx.display(key, false)?;
    Ok(shown == "length" || function && shown == "name")
}

pub(in crate::managed::dynamic) fn get_own(ctx: &Context, on: &Value, key: &Value) -> Res<Value> {
    let fields = on.collection_fields();
    match ctx.raw_get(fields.as_ref().unwrap_or(on), key)? {
        Some(v) => Ok(unhole(v)),
        None => ctx.detail(abi::TYPE, "the object does not have this member"),
    }
}

pub(in crate::managed::dynamic) fn set_own(ctx: &Context, on: &Value, key: &Value, value: Value) -> Res<Value> {
    let fields = on.collection_fields();
    if !ctx.t_replace_own(fields.as_ref().unwrap_or(on), key, value)? { return ctx.detail(abi::TYPE, "the object does not have this member"); }
    Ok(Value::NIL)
}

pub(in crate::managed::dynamic) fn add_own(ctx: &Context, on: &Value, key: &Value, value: Value) -> Res<Value> {
    if ctx.has_own(on, key)? { return ctx.detail(abi::TYPE, "the object has this member already"); }
    // Nothing lists such a name.
    let unlisted = ctx.text_of(key).is_some_and(|t| t.bytes().starts_with(abi::OWN_NAME));
    ctx.t_define(on, key, value, unlisted)?;
    Ok(Value::NIL)
}

fn owns(ctx: &Context, on: &Value, key: &Value) -> Res<bool> {
    Ok(ctx.has_own(on, key)? || ctx.rules().has(Rules::PRIMITIVE_KEYS) && implied_key(ctx, on, key)?)
}

fn all_keys(ctx: &Context, subject: &Value, marker: Option<&Value>) -> Res<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut listed = Listed::default();
    let mut current = subject.clone();
    // What the program added to the kind of the last value and to all objects comes after its prototypes.
    let mut added: Option<alloc::vec::IntoIter<Value>> = None;
    let mut chain = alloc::vec![subject.clone()];
    for depth in 0..4096 {
        let hidden = match marker {
            Some(key) if depth > 0 && !key.is_nil() => ctx.raw_get(&current, key)?.is_some(),
            _ => false,
        };
        if !hidden {
            let (names, distinct) = own_names(ctx, &current)?;
            if depth == 0 && (distinct || is_plain_text(&current) || current.read_table(|t| t.text_elements().is_some()) == Some(true)) {
                out = names;
            } else {
                'names: for key in names {
                    if listed.has(ctx, &out, &key)? { continue; }
                    // A non-enumerable descriptor shadows the name without contributing it to out.
                    if marker.is_none() {
                        for nearer in &chain[..depth] { if owns(ctx, nearer, &key)? { continue 'names; } }
                    }
                    ctx.push(&mut out, key)?;
                }
            }
        }
        let next = if added.is_none() { prototype(&current) } else { Value::NIL };
        if next.handle().is_some() {
            current = next;
        } else {
            if added.is_none() { added = Some(ctx.t_added_to(&current)?.into_iter()); }
            let Some(table) = added.as_mut().and_then(Iterator::next) else { break };
            current = table;
        }
        ctx.push(&mut chain, current.clone())?;
    }
    sequence(ctx, out)
}

fn instance(ctx: &Context, v: &Value, class: &Value) -> Res<bool> {
    if class.table_kind() == Some(abi::TUPLE) {
        for c in snapshot(ctx, class)? {
            if instance(ctx, v, &c)? { return Ok(true); }
        }
        return Ok(false);
    }
    ctx.instance_of(v, class)
}

/// Whether `base` is `class` or on its prototype chain.
fn subclass(ctx: &Context, class: &Value, base: &Value) -> Res<bool> {
    if base.table_kind() == Some(abi::TUPLE) {
        for b in snapshot(ctx, base)? {
            if subclass(ctx, class, &b)? { return Ok(true); }
        }
        return Ok(false);
    }
    if ctx.rules().has(Rules::FIELD_ROLES) && class.table_kind() == Some(abi::CLASS) && base.table_kind() == Some(abi::CLASS) {
        return ctx.derives_from(class, base);
    }
    let mut current = class.clone();
    for _ in 0..4096 {
        if ctx.identical(&current, base) { return Ok(true); }
        let next = prototype(&current);
        if next.handle().is_none() { return Ok(false); }
        current = next;
    }
    Ok(false)
}

/// `select('#', ...)` counts, `select(n, ...)` returns the values from `n`,
/// counting from the end when negative.
fn select(ctx: &Context, args: &[Value]) -> Res<Value> {
    let rest = args.get(1..).unwrap_or(&[]);
    let first = arg(args, 0);
    if first.is_text() && ctx.display(&first, false)? == "#" {
        return Ok(int_out(ctx, rest.len() as i64));
    }
    let n = ctx.to_int(&first)?;
    let len = rest.len() as i64;
    let from = match n {
        0 => return ctx.argument_error(abi::DOMAIN, 1, "index out of range"),
        n if n < 0 => match len.checked_add(n) {
            Some(f) if f >= 0 => f,
            _ => return ctx.argument_error(abi::DOMAIN, 1, "index out of range"),
        },
        n => n - 1,
    };
    let from = from.min(len) as usize;
    give(ctx, cloned(ctx, &rest[from..])?)
}

impl Context {
    /// Bytes of the slots in use, in kilobytes.
    fn live_kilobytes(&self) -> f64 {
        self.heap.live_bytes() as f64 / 1024.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::{with_names, with_rules_budget};

    fn rules() -> Rules {
        Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::TEXT_KEYS).with(Rules::FIELDS_ARE_KEYS).with(Rules::PROTOTYPE_FIELD).with(Rules::DOUBLE_NUMBERS)
            .with(Rules::SPARSE_LISTS).with(Rules::PRIMITIVE_KEYS)
    }

    #[test]
    fn large_text_wrapper_uses_one_object_and_no_stored_positions() {
        // Enough bytes for the input text, only sixteen live managed objects.
        with_rules_budget(rules(), 16, (4 << 20) / crate::heap::CHUNK_BYTES as u32, |ctx| {
            let before = ctx.heap.live_objects();
            let mut input = "a".repeat(3_000_000);
            input.push('z');
            let text = ctx.new_text(&input).unwrap();
            drop(input);
            let wrapper = call(ctx, Intrinsic::ToObject, &[text]).unwrap();
            assert_eq!(ctx.heap.live_objects(), before + 1);
            assert_eq!(wrapper.read_table(|t| t.entries()), Some(0));
            let last = Value::num(3_000_000.0);
            assert_eq!(ctx.display(&ctx.get(&wrapper, &last).unwrap(), false).unwrap(), "z");
            assert!(ctx.has_attribute(&wrapper, &last).unwrap());
            assert!(!ctx.has_attribute(&wrapper, &Value::num(3_000_001.0)).unwrap());
            let length = ctx.new_text("length").unwrap();
            assert_eq!(ctx.field(&wrapper, &length).unwrap().as_num(), Some(3_000_001.0));
            let keys = ctx.iterate_own(&wrapper, 1).unwrap();
            assert_eq!(ctx.display(&ctx.advance(&keys).unwrap().unwrap(), false).unwrap(), "0");
            drop(keys);
            assert_eq!(wrapper.read_table(|t| t.entries()), Some(0));
            drop(wrapper);
            assert_eq!(ctx.heap.live_objects(), before);
        });
    }

    #[test]
    fn text_properties_are_fixed_data_even_on_the_prototype_chain() {
        let rules = rules().with(Rules::IGNORED_WRITES).with(Rules::DELETE_RESULT);
        with_names(rules, &["length", "0", "1", "3", "7", "tag", "01", "\0slot"], |ctx| {
            let text = ctx.new_text("a🙂").unwrap();
            let wrapper = call(ctx, Intrinsic::ToObject, &[text.clone()]).unwrap();
            ctx.set_field(&wrapper, ctx.constant(7), text.clone()).unwrap();
            for i in [5, 4, 6, 3] { ctx.set_field(&wrapper, ctx.constant(i), Value::int(9)).unwrap(); }
            let names = |keys: Vec<Value>| keys.iter().map(|k| ctx.display(k, false).unwrap()).collect::<Vec<_>>();
            assert_eq!(names(own_items(ctx, &wrapper, 1).unwrap()), ["0", "1", "2", "3", "7", "tag", "01"]);
            assert_eq!(names(ctx.every_key(&wrapper).unwrap()), ["0", "1", "2", "3", "7", "length", "tag", "01"]);
            let child = ctx.new_object_with(abi::OBJECT, &wrapper).unwrap();
            for i in 0..3 {
                let key = ctx.constant(i);
                let entry = ctx.t_own_entry(&wrapper, key).unwrap().unwrap();
                assert_eq!(entry[0].as_bool(), Some(i != 0));
                assert_eq!(entry[2].as_bool(), Some(false));
                assert_eq!(entry[3].as_bool(), Some(false));
                assert!(ctx.has_own(&wrapper, key).unwrap());
                assert!(!ctx.t_delete_with(&wrapper, key, false).unwrap());
                for on in [&wrapper, &child] {
                    assert!(ctx.write_refused(on, key).unwrap());
                    ctx.set_field(on, key, Value::int(99)).unwrap();
                    assert!(ctx.has_attribute(on, key).unwrap());
                    assert!(ctx.identical(&ctx.field(on, key).unwrap(), &entry[1]));
                }
                assert!(!ctx.has_own(&child, key).unwrap());
            }
            for exclusions in [None, Some(&[][..])] {
                let copy = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                ctx.t_copy_properties(&copy, &wrapper, exclusions).unwrap();
                assert!(!ctx.has_own(&copy, ctx.constant(0)).unwrap());
                for i in 0..3 {
                    let unit = ctx.get(&copy, &Value::int(i)).unwrap();
                    assert!(ctx.identical(&unit, &ctx.text_at(&text, i as usize).unwrap()));
                }
            }
        });
    }

    #[test]
    fn ordered_keys_do_not_read_accessors_or_show_collection_entries() {
        with_names(rules().with(Rules::COLLECTION_FIELDS), &["name", "3", "entry"], |ctx| {
            let map = ctx.intrinsic(Intrinsic::MapFrom, Vec::new()).unwrap();
            ctx.raw_set(&map, ctx.constant(2).clone(), Value::int(9)).unwrap();
            for on in [map, ctx.new_table(Table::new(abi::OBJECT)).unwrap()] {
                ctx.t_accessors(&on, ctx.constant(0), Some(Value::NIL), None).unwrap();
                ctx.set_field(&on, ctx.constant(1), Value::int(7)).unwrap();
                for keys in [own_items(ctx, &on, 1).unwrap(), ctx.every_key(&on).unwrap()] {
                    assert_eq!(keys.iter().map(|k| ctx.display(k, false).unwrap()).collect::<Vec<_>>(), ["3", "name"]);
                }
            }
        });
    }

    #[test]
    fn values_without_a_table_have_the_keys_of_their_kind() {
        with_names(rules(), &[], |ctx| {
            let run = |id: Intrinsic, v: &Value| call(ctx, id, core::slice::from_ref(v));
            let shown = |v: &Value| ctx.display(v, false).unwrap();
            let text = ctx.new_text("ab").unwrap();
            let keys = snapshot(ctx, &run(Intrinsic::ObjectKeys, &text).unwrap()).unwrap();
            assert!(keys.iter().all(Value::is_text));
            assert_eq!(keys.iter().map(shown).collect::<Vec<_>>(), ["0", "1"]);
            let entries = snapshot(ctx, &run(Intrinsic::ObjectEntries, &text).unwrap()).unwrap();
            assert_eq!(snapshot(ctx, &entries[1]).unwrap().iter().map(shown).collect::<Vec<_>>(), ["1", "b"]);
            for v in [Value::num(1.5), Value::bool(true)] {
                for id in [Intrinsic::ObjectKeys, Intrinsic::ObjectValues, Intrinsic::ObjectEntries, Intrinsic::AllKeys] {
                    assert!(snapshot(ctx, &run(id, &v).unwrap()).unwrap().is_empty());
                }
                let key = ctx.new_text("a").unwrap();
                assert_eq!(call(ctx, Intrinsic::HasOwn, &[v.clone(), key.clone()]).unwrap().as_bool(), Some(false));
                assert!(call(ctx, Intrinsic::HasAttribute, &[v, key]).is_err());
                assert_eq!(ctx.pending.take(), TYPE);
            }
            for v in [Value::NIL, Value::NULL] {
                for id in [Intrinsic::ObjectKeys, Intrinsic::ObjectValues, Intrinsic::HasOwn] {
                    assert!(run(id, &v).is_err());
                    assert_eq!(ctx.pending.take(), TYPE);
                }
            }
        });
    }

    #[test]
    fn plain_objects_list_the_same_as_their_iterator() {
        for rules in [rules(), rules().with(Rules::ITERATOR_RECORDS)] {
            with_names(rules, &["x", "y"], |ctx| {
                let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                let check = || for mode in 0..3 {
                    let quick = own_items(ctx, &object, mode).unwrap();
                    let slow = drain(ctx, &ctx.iterate_own(&object, mode).unwrap()).unwrap();
                    assert_eq!(quick.len(), slow.len());
                    for (a, b) in quick.iter().zip(&slow) {
                        assert_eq!(a.table_kind(), b.table_kind());
                        if mode == 2 {
                            let (a, b) = (snapshot(ctx, a).unwrap(), snapshot(ctx, b).unwrap());
                            assert!(a.len() == 2 && a.iter().zip(&b).all(|(a, b)| ctx.identical(a, b)));
                        } else { assert!(ctx.identical(a, b)); }
                    }
                };
                check();
                for i in 0..2 { ctx.raw_set(&object, ctx.constant(i).clone(), Value::num(f64::from(i))).unwrap(); }
                check();
                // The names of positions come first.
                for name in ["3", "20", "1"] {
                    ctx.raw_set(&object, ctx.new_text(name).unwrap(), Value::num(3.0)).unwrap();
                    check();
                }
                assert_eq!(ctx.t_plain_fields(&object).unwrap().unwrap().len(), 5);
            });
        }
    }

    #[test]
    fn own_names_are_distinct_but_inherited_names_can_be_shadowed() {
        with_names(rules(), &["first", "shared name", "last", "marker", "2"], |ctx| {
            let object = || ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let (child, parent, base) = (object(), object(), object());
            for (on, names) in [(&child, [0, 1]), (&parent, [1, 2]), (&base, [2, 3])] {
                for i in names { ctx.raw_set(on, ctx.constant(i).clone(), Value::int(1)).unwrap(); }
                assert!(own_names(ctx, on).unwrap().1);
            }
            ctx.t_set_prototype(&child, parent.clone()).unwrap();
            ctx.t_set_prototype(&parent, base.clone()).unwrap();
            let names = |marker: &Value| {
                let keys = all_keys(ctx, &child, Some(marker)).unwrap();
                snapshot(ctx, &keys).unwrap().iter().map(|k| ctx.display(k, false).unwrap()).collect::<Vec<_>>()
            };
            assert_eq!(names(&Value::NIL), ["first", "shared name", "last", "marker"]);
            assert_eq!(names(ctx.constant(3)), ["first", "shared name", "last"]);
            // A dictionary key can shadow a longer name stored on a shape.
            ctx.raw_set(&child, ctx.new_text("new field").unwrap(), Value::int(2)).unwrap();
            ctx.raw_set(&child, ctx.new_text("shared name").unwrap(), Value::int(3)).unwrap();
            assert_eq!(names(&Value::NIL), ["first", "shared name", "new field", "last", "marker"]);
            ctx.t_hide(&child, ctx.constant(1), true).unwrap();
            ctx.raw_set(&child, ctx.constant(4).clone(), Value::int(4)).unwrap();
            assert!(own_names(ctx, &child).unwrap().1);
            assert_eq!(names(&Value::NIL), ["2", "first", "new field", "shared name", "last", "marker"]);
            let keys = all_keys(ctx, &child, None).unwrap();
            let visible = snapshot(ctx, &keys).unwrap().iter().map(|k| ctx.display(k, false).unwrap()).collect::<Vec<_>>();
            assert_eq!(visible, ["2", "first", "new field", "last", "marker"]);
        });
    }

    #[test]
    fn many_keys_are_found_by_their_hash_as_one_by_one() {
        with_names(rules(), &[], |ctx| {
            let key = |i: usize| match i % 3 {
                0 => Value::int(i as i64),
                1 => ctx.new_text(&alloc::format!("{i}")).unwrap(),
                _ => ctx.new_text(&alloc::format!("a longer name {i}")).unwrap(),
            };
            let (mut listed, mut keys) = (Listed::default(), vec![]);
            for i in 0..3 * Listed::MANY {
                assert!(!listed.has(ctx, &keys, &key(i)).unwrap());
                keys.push(key(i));
                for k in 0..=i { assert!(listed.has(ctx, &keys, &key(k)).unwrap()); }
            }
        });
    }

    #[test]
    fn projected_fields_keep_only_the_requested_owners_and_read_current_slots() {
        with_names(rules(), &["one", "longer name"], |ctx| {
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let value = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = || value.payload().unwrap().strong();
            for i in 0..2 { ctx.raw_set(&object, ctx.constant(i).clone(), value.clone()).unwrap(); }
            let before = owners();
            let keys = own_items(ctx, &object, 1).unwrap();
            assert_eq!(owners(), before);
            let values = own_items(ctx, &object, 0).unwrap();
            assert_eq!(owners(), before + 2);
            ctx.raw_set(&object, ctx.constant(1).clone(), Value::int(8)).unwrap();
            assert!(values.iter().all(|v| v.same(&value)));
            assert_eq!(own_items(ctx, &object, 0).unwrap()[1].as_index(), Some(8));
            ctx.t_hide(&object, ctx.constant(0), true).unwrap();
            assert_eq!(own_items(ctx, &object, 1).unwrap().len(), 1);
            assert_eq!(keys.len(), 2);
            assert!(ctx.identical(&keys[0], ctx.constant(0)) && ctx.identical(&keys[1], ctx.constant(1)));
        });
    }

    #[test]
    fn internal_names_are_absent_from_enumeration_copies_and_console_output() {
        with_names(rules().with(Rules::INSPECTS_VALUES), &["\0x", "visible", "\0another internal slot"], |ctx| {
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            for i in 0..3 {
                ctx.set_field(&object, ctx.constant(i), Value::int(i64::from(i))).unwrap();
            }
            assert!(ctx.has_own(&object, ctx.constant(0)).unwrap());
            assert!(ctx.has_own(&object, ctx.constant(2)).unwrap());
            for id in [Intrinsic::AllKeys, Intrinsic::OwnKeys, Intrinsic::ObjectKeys, Intrinsic::ObjectEntries, Intrinsic::ObjectValues] {
                let listed = call(ctx, id, core::slice::from_ref(&object)).unwrap();
                assert_eq!(snapshot(ctx, &listed).unwrap().len(), 1);
            }
            for excluded in [None, Some(&[][..])] {
                let copy = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                ctx.t_copy_properties(&copy, &object, excluded).unwrap();
                assert_eq!(copy.read_table(|t| t.entries()), Some(1));
                assert_eq!(ctx.field(&copy, ctx.constant(1)).unwrap().as_index(), Some(1));
            }
            #[cfg(feature = "aot-lib-display")]
            assert_eq!(inspect::inspect_if(ctx, &object).unwrap().as_deref(), Some("{ visible: 1 }"));
        });
    }

    #[test]
    fn lengths_and_positions_are_own_keys() {
        with_names(rules(), &[], |ctx| {
            let has = |v: &Value, key: &str| {
                call(ctx, Intrinsic::HasOwn, &[v.clone(), ctx.new_text(key).unwrap()]).unwrap().as_bool().unwrap()
            };
            let text = ctx.new_text("ab").unwrap();
            assert!(has(&text, "length") && has(&text, "1") && !has(&text, "2") && !has(&text, "01") && !has(&text, "name"));
            let list = ctx.new_list(abi::LIST, alloc::vec![Value::int(4)]).unwrap();
            assert!(has(&list, "length") && has(&list, "0") && !has(&list, "1"));
            assert!(has(&Value::plain(Word::native(Intrinsic::Floor as u32)), "name"));
        });
    }
}
