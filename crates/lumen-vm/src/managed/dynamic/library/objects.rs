use super::*;
use super::maps::pairs;

#[inline(never)]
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
            let own = with_items(&subject, |items| items.len());
            match own {
                Some(n) => Ok(int_out(ctx, n as i64)),
                None if subject.is_text() => Ok(int_out(ctx, ctx.text_units(&subject) as i64)),
                None => Ok(int_out(ctx, ctx.length(&subject)? as i64)),
            }
        }
        I::Freeze => {
            freeze(&subject);
            Ok(subject)
        }
        I::IsFrozen => Ok(Value::bool(is_frozen(&subject))),
        I::ObjectKeys => sequence(ctx, drain(ctx, &ctx.iterate_own(&subject, 1)?)?),
        I::UniqueKey => {
            let n = ctx.state().unique.get() + 1;
            ctx.state().unique.set(n);
            let description = if subject.is_nil() { String::new() } else { ctx.display(&subject, false)? };
            let key = ctx.new_text(&alloc::format!("\0sym{n}\u{1}{description}"))?;
            ctx.intrinsic(Intrinsic::ToSymbol, vec![key])
        }
        I::SymbolDescription => {
            let Some(text) = ctx.text_of(&subject) else { return Ok(Value::NIL) };
            let Some(s) = text.str().or_else(|| core::str::from_utf8(text.bytes()).ok()) else { return Ok(Value::NIL) };
            if let Some(rest) = s.strip_prefix("\0for:") { return ctx.new_text(rest); }
            match (s.strip_prefix("\0sym"), s.split_once('\u{1}')) {
                (Some(_), Some((_, d))) => ctx.new_text(d),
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
        I::OwnKeys => sequence(ctx, ctx.every_key(&subject)?.into_iter().filter(|k| !super::super::text::is_symbol(k)).collect()),
        I::AllKeys => all_keys(ctx, &subject, &arg(args, 1)),
        I::ConstructList => {
            let items = snapshot(ctx, &arg(args, 1))?;
            let made = ctx.construct_value(&subject, items)?;
            // What was made for another class than the one that made it.
            if let Some(target) = args.get(2).filter(|t| !t.is_empty() && !t.same(&subject)) {
                let proto = ctx.field(target, &ctx.new_text("prototype")?)?;
                if !proto.is_empty() { ctx.t_set_prototype(&made, proto)?; }
            }
            Ok(made)
        }
        I::Globals => Ok(ctx.state().globals.clone()),
        I::Unavailable => ctx.raise(UNSUPPORTED),
        I::ObjectValues => sequence(ctx, drain(ctx, &ctx.iterate_own(&subject, 0)?)?),
        I::ObjectEntries => sequence(ctx, drain(ctx, &ctx.iterate_own(&subject, 2)?)?),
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
        I::AddOwn => {
            let key = arg(args, 1);
            if ctx.has_own(&subject, &key)? { return ctx.detail(abi::TYPE, "the object has this member already"); }
            ctx.t_define(&subject, &key, arg(args, 2), false)?;
            Ok(Value::NIL)
        }
        I::ToObject => if subject.is_empty() { ctx.detail(abi::TYPE, "no object stands for a missing value") } else { Ok(subject) },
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
            let object = ctx.new_object_with(abi::OBJECT, &subject)?;
            if let Some(props) = opt(args, 1) {
                for (k, v) in pairs(ctx, props)? { ctx.set(&object, k, v)?; }
            }
            Ok(object)
        }
        I::HasOwn => Ok(Value::bool(ctx.has_own(&subject, &arg(args, 1))?)),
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
        I::TrySetAttribute => {
            if ctx.write_refused(&subject, &arg(args, 1))? { return Ok(Value::bool(false)); }
            ctx.set_field(&subject, &arg(args, 1), arg(args, 2))?;
            Ok(Value::bool(true))
        }
        I::HasAttribute => Ok(Value::bool(ctx.has_attribute(&subject, &arg(args, 1))?)),
        I::DeleteAttribute => {
            if ctx.remove(&subject, &arg(args, 1))?.is_none() && ctx.rules().has(Rules::MISSING_THROWS) {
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

pub(super) fn get_own(ctx: &Context, on: &Value, key: &Value) -> Res<Value> {
    match ctx.raw_get(on, key)? {
        Some(v) => Ok(unhole(v)),
        None => ctx.detail(abi::TYPE, "the object does not have this member"),
    }
}

pub(super) fn set_own(ctx: &Context, on: &Value, key: &Value, value: Value) -> Res<Value> {
    if !ctx.t_replace_own(on, key, value)? { return ctx.detail(abi::TYPE, "the object does not have this member"); }
    Ok(Value::NIL)
}

fn all_keys(ctx: &Context, subject: &Value, marker: &Value) -> Res<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut current = subject.clone();
    for depth in 0..4096 {
        let hidden = depth > 0 && !marker.is_nil() && ctx.raw_get(&current, marker)?.is_some();
        if !hidden {
            for key in drain(ctx, &ctx.iterate_own(&current, 1)?)? {
                if out.iter().any(|seen| ctx.identical(seen, &key)) { continue; }
                reserve(ctx, &mut out, 1)?;
                out.push(key);
            }
        }
        let next = prototype(&current);
        if next.handle().is_none() { break; }
        current = next;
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
        let bytes: usize = self.heap.census().iter().map(|&(_, used, _, size)| used.saturating_mul(size)).sum();
        bytes as f64 / 1024.0
    }
}
