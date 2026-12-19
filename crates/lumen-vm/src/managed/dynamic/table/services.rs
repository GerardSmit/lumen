//! The table services of compiled code.
use alloc::vec;
use super::cursor::Yield;
use super::*;

fn slice_args(ctx: &Context, r: &Regs, first: u32) -> Res<(Option<i64>, Option<i64>, i64)> {
    let operand = |i: u32| -> Res<Option<i64>> {
        let v = r.get(first + i);
        if v.is_nil() { Ok(None) } else { ctx.to_int(&v).map(Some) }
    };
    let step = operand(2)?.unwrap_or(1);
    if step == 0 { return ctx.raise(abi::DOMAIN); }
    Ok((operand(0)?, operand(1)?, step))
}

/// The values of the open result window, which a consumer takes.
/// Tell compiled code in scratch register `site`, unless that is 0, which shape and slot it may
/// find the field of its site in next time.
fn fill_site(r: &Regs, site: u32, found: Option<(u64, u32)>) {
    if site == 0 { return; }
    let (shape, slot) = found.unwrap_or((0, 0));
    r.set(site, Value::plain(Word { tag: abi::NIL, aux: slot, bits: shape }));
}

fn take_pack(ctx: &Context, into: &mut Vec<Value>) -> Res<()> {
    let pack = core::mem::take(&mut *ctx.state().pack.borrow_mut());
    for v in pack { ctx.push(into, v)?; }
    Ok(())
}

impl Context {
    /// The shape of the layout constant `index`, one for the program. The program keeps it until
    /// it ends, so compiled code may name it by its address.
    fn t_layout_shape(&self, index: u32) -> Res<alloc::rc::Rc<Shape>> {
        let layouts = &self.state().layouts;
        if let Some(Some(shape)) = layouts.borrow().get(index as usize) { return Ok(shape.clone()); }
        let names = self.t_layout_names(index)?;
        if names.len() > abi::MAX_FIELDS { return self.detail(abi::TYPE, "a layout has too many fields"); }
        let mut kept = layouts.borrow_mut();
        let at = index as usize;
        let len = kept.len();
        let room = len > at || kept.try_reserve(at + 1 - len).is_ok();
        let shape = alloc::rc::Rc::new(Shape::layout(names.into_boxed_slice(), room));
        if room {
            if kept.len() <= at { kept.resize(at + 1, None); }
            kept[at] = Some(shape.clone());
        }
        Ok(shape)
    }

    /// The names a layout constant lists, as the text constants of the module where it has them, so
    /// that a field name of the program is the very value the shape holds.
    fn t_layout_names(&self, index: u32) -> Res<Vec<Value>> {
        let listed = self.constant(index).read_table(|t| t.items.to_vec()).unwrap_or_default();
        let mut names = Vec::new();
        if names.try_reserve_exact(listed.len()).is_err() { return self.exhausted(); }
        for name in listed {
            let own = self.state().module.constants.iter().find(|c| c.same(&name) || (c.is_text() && self.identical(c, &name))).cloned();
            names.push(own.unwrap_or(name));
        }
        Ok(names)
    }

    /// Give a new instance the slots of the class `from`, when that has a shape.
    pub(in crate::managed::dynamic) fn t_give_slots(&self, object: &Value, from: &Value) -> Res<()> {
        let Some(shape) = from.read_table(|t| t.shape().cloned()).flatten() else { return Ok(()) };
        if object.read_table(|t| t.shape().is_some()) != Some(false) { return Ok(()); }
        let fixed = self.t_born_slots(shape)?;
        object.with_table(|t| t.use_fixed(fixed));
        Ok(())
    }

    /// The slots of an instance of a layout of `shape`. The fields a layout declares exist from
    /// birth, so the first store into one only replaces it.
    pub(in crate::managed::dynamic) fn t_born_slots(&self, shape: alloc::rc::Rc<Shape>) -> Res<Fixed> {
        let count = shape.names.len();
        let mut slots = Vec::new();
        if slots.try_reserve_exact(count).is_err() { return self.exhausted(); }
        slots.resize_with(count, || Value::NIL);
        Ok(Fixed { shape, slots })
    }
}

service! {
    fn lumen_d1_get_index(ctx, r, a, b, c, imm) {
        if let Some(v) = r.peek(b, |on| r.peek(c, |key| ctx.t_item(on, key).or_else(|| ctx.t_entry(on, key)).or_else(|| ctx.t_named_entry(on, key)))) {
            r.set(a, v);
            return Ok(());
        }
        let value = ctx.get(&r.get(b), &r.get(c))?;
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_set_index(ctx, r, a, b, c, imm) {
        if r.peek(b, |on| r.peek(c, |key| r.peek(a, |v| ctx.t_set_item(on, key, v) || ctx.t_set_entry(on, key, v) || ctx.t_set_named_entry(on, key, v)))) { return Ok(()); }
        ctx.set(&r.get(b), r.get(c), r.get(a))
    }

    fn lumen_d1_get_field(ctx, r, a, b, c, imm) {
        let site = c >> 1;
        if let Some((v, found)) = r.peek(b, |on| ctx.t_read_site(on, ctx.constant(imm))) {
            r.set(a, v);
            fill_site(&r, site, found);
            return Ok(());
        }
        let length = r.peek(b, |on| ctx.t_library_length(on, ctx.constant(imm)));
        fill_site(&r, site, length.map(|shape| (shape, abi::LENGTH_SLOT)));
        let name = ctx.constant(imm).clone();
        let value = ctx.t_read(&r.get(b), &name, c & 1 == 1)?;
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_get_kept(ctx, r, a, b, c, imm) {
        let site = (c as usize).checked_sub(1);
        if let Some(v) = site.and_then(|s| r.peek(b, |on| ctx.t_field_for_site(s, on, ctx.constant(imm)))) {
            r.set(a, v);
            return Ok(());
        }
        let value = ctx.t_read(&r.get(b), &ctx.constant(imm).clone(), false)?;
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_get_called(ctx, r, a, b, c, imm) {
        let site = (c as usize).checked_sub(1);
        if let Some((method, _)) = site.and_then(|s| r.peek(b, |on| ctx.method_at_site(s, on))) {
            r.set(a, method);
            return Ok(());
        }
        if let Some((v, _)) = r.peek(b, |on| ctx.t_read_site(on, ctx.constant(imm))) {
            r.set(a, v);
            return Ok(());
        }
        let (on, name) = (r.get(b), ctx.constant(imm).clone());
        if let Some(method) = site.and_then(|s| ctx.t_library_for_site(s, &on, &name)) {
            r.set(a, method);
            return Ok(());
        }
        let kept = site.filter(|_| !ctx.rules().has(Rules::FIELD_ROLES)).and_then(|s| ctx.t_method_for_site(s, &on, &name));
        let value = match kept {
            Some(function) => function,
            None => ctx.t_read(&on, &name, true)?,
        };
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_set_field(ctx, r, a, b, c, imm) {
        let value = match r.peek(b, |on| ctx.t_add_step(on, ctx.constant(imm), r.get(a))) {
            Ok(()) => { fill_site(&r, c, None); return Ok(()); }
            Err(value) => value,
        };
        let value = match r.peek(b, |on| ctx.t_write_site(on, ctx.constant(imm), value)) {
            Ok(found) => { fill_site(&r, c, found); return Ok(()); }
            Err(value) => value,
        };
        fill_site(&r, c, None);
        let (on, name) = (r.get(b), ctx.constant(imm).clone());
        let value = match ctx.t_add_known(&on, &name, value) {
            Ok(done) => return done,
            Err(value) => value,
        };
        ctx.set_field(&on, &name, value)
    }

    fn lumen_d1_method(ctx, r, a, b, c, imm) {
        if let Some((method, passes)) = (c != 0).then(|| r.peek(b, |on| ctx.method_at_site(c as usize - 1, on))).flatten() {
            r.set(a + 1, if passes { r.get(b) } else { Value::HOLE });
            r.set(a, method);
            return Ok(());
        }
        let name = ctx.constant(imm).clone();
        let receiver = r.get(b);
        // A value without fields of its own finds the methods of its kind, in every language.
        let library = (c != 0).then(|| ctx.t_library_for_site(c as usize - 1, &receiver, &name)).flatten();
        let (function, receiver) = if let Some(method) = library {
            (method, receiver)
        } else if let Some(method) = ctx.t_library_method(&receiver, &name)? {
            (method, receiver)
        } else if ctx.rules().has(Rules::FIELD_ROLES) {
            match ctx.t_plain_method(&receiver, &name)? {
                Some(method) => {
                    if c != 0 { ctx.keep_method(c as usize - 1, &receiver, &method, true, |l| l.t_watch_classes(&receiver)); }
                    (method, receiver)
                }
                None => {
                    let found = ctx.t_read(&receiver, &name, false)?;
                    if c != 0 { ctx.keep_class_method(c as usize - 1, &receiver, &name, &found); }
                    (found, Value::HOLE)
                }
            }
        } else if c != 0 {
            let found = ctx.t_method_for_site(c as usize - 1, &receiver, &name);
            (match found { Some(f) => f, None => ctx.t_method(&receiver, &name)? }, receiver)
        } else {
            let hinted = ctx.t_read_hinted(&receiver, &name);
            (match hinted { Some(f) => f, None => ctx.t_method(&receiver, &name)? }, receiver)
        };
        r.set(a + 1, receiver);
        r.set(a, function);
        Ok(())
    }

    fn lumen_d1_get_global(ctx, r, a, b, c, imm) {
        if let Some((v, cell, replaces)) = ctx.global_at_hint(imm) {
            if cell != 0 { ctx.keep_global(imm, cell, replaces); }
            r.set(a, v);
            return Ok(());
        }
        let name = ctx.constant(imm).clone();
        let globals = ctx.state().globals.clone();
        ctx.hint_global(imm);
        match ctx.raw_get(&globals, &name)? {
            Some(v) if v.tag() != abi::HOLE => r.set(a, v),
            Some(_) => return ctx.missing_name(&name),
            None if c == 0 && (ctx.rules().has(Rules::MISSING_THROWS) || ctx.rules().has(Rules::UNBOUND_NAMES_THROW)) => return ctx.missing_name(&name),
            None => r.set(a, Value::NIL),
        }
        Ok(())
    }

    fn lumen_d1_set_global(ctx, r, a, b, c, imm) {
        let Err(value) = ctx.replace_global(imm, r.get(a)) else { return Ok(()) };
        let name = ctx.constant(imm).clone();
        let globals = ctx.state().globals.clone();
        ctx.raw_set(&globals, name, value)?;
        ctx.hint_global(imm);
        Ok(())
    }

    fn lumen_d1_delete(ctx, r, a, b, c, imm) {
        let existed = ctx.t_delete(&r.get(a), &r.get(b))?;
        r.set(c, Value::bool(existed));
        Ok(())
    }

    fn lumen_d1_contains(ctx, r, a, b, c, imm) {
        let found = ctx.contains(&r.get(c), &r.get(b))?;
        r.set(a, Value::bool(found));
        Ok(())
    }

    fn lumen_d1_slice(ctx, r, a, b, c, imm) {
        if let Some(done) = ctx.t_slice_by_hook(&r.get(b), &r, c, None)? {
            r.set(a, done);
            return Ok(());
        }
        let (start, stop, step) = slice_args(ctx, &r, c)?;
        let value = ctx.t_slice(&r.get(b), start, stop, step)?;
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_set_slice(ctx, r, a, b, c, imm) {
        if ctx.t_slice_by_hook(&r.get(a), &r, c, Some(r.get(b)))?.is_some() { return Ok(()); }
        let (start, stop, step) = slice_args(ctx, &r, c)?;
        let values = ctx.collect(&r.get(b))?;
        ctx.t_set_slice(&r.get(a), values, start, stop, step)
    }

    fn lumen_d1_get_super(ctx, r, a, b, c, imm) {
        let name = ctx.constant(imm).clone();
        let value = ctx.t_super(&r.get(b), &r.get(c), &name)?;
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_get_private(ctx, r, a, b, c, imm) {
        let key = ctx.constant(imm & !abi::SHARED_MEMBER);
        let value = ctx.t_get_private(&r.get(b), &r.get(c), key, imm & abi::SHARED_MEMBER != 0)?;
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_set_private(ctx, r, a, b, c, imm) {
        let key = ctx.constant(imm & !abi::SHARED_MEMBER);
        ctx.t_set_private(&r.get(b), &r.get(c), key, r.get(a), imm & abi::SHARED_MEMBER != 0)
    }

    fn lumen_d1_new(ctx, r, a, b, c, imm) {
        let room = if c == 0 { b as usize } else { c as usize };
        let value = match imm {
            abi::LIST | abi::TUPLE | abi::VALUE if c == 0 => {
                let mut items = Vec::new();
                if items.try_reserve(room).is_err() { return ctx.exhausted(); }
                ctx.new_list(imm, items)?
            }
            abi::LIST | abi::TUPLE | abi::VALUE => ctx.new_list(imm, r.list(ctx, b, c)?)?,
            abi::SET => {
                let set = ctx.new_table(Table::new(abi::SET))?;
                for i in 0..c { ctx.raw_set(&set, r.get(b + i), Value::bool(true))?; }
                set
            }
            abi::MAP | abi::OBJECT if c == 0 && room > 0 => {
                let fixed = match ctx.t_root(imm) {
                    Some(root) => match Fixed::grown(root, room) { Some(fixed) => Some(fixed), None => return ctx.exhausted() },
                    None => None,
                };
                ctx.new_table_with(imm, |t| if let Some(fixed) = fixed { t.use_fixed(fixed) })?
            }
            abi::MAP | abi::OBJECT | abi::CLASS => 'made: {
                if let Some(table) = ctx.t_new_shaped(imm, c as usize, |i| (r.get(b + 2 * i as u32), r.get(b + 2 * i as u32 + 1)))? {
                    break 'made table;
                }
                let table = ctx.new_table(Table::new(imm))?;
                if table.with_table(|t| t.reserve_entries(room)) != Some(true) { return ctx.exhausted(); }
                for i in 0..c { ctx.raw_set(&table, r.get(b + 2 * i), r.get(b + 2 * i + 1))?; }
                table
            }
            _ => return ctx.raise(abi::TYPE),
        };
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_new_object(ctx, r, a, b, c, imm) {
        let mut object = Table::new(imm);
        object.proto = r.get(b);
        let value = ctx.new_table(object)?;
        if imm == abi::OBJECT { ctx.t_give_slots(&value, &r.get(b))?; }
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_use_layout(ctx, r, a, b, c, imm) {
        let shape = ctx.t_layout_shape(imm)?;
        let fixed = Fixed { shape, slots: Vec::new() };
        match r.peek(a, |class| class.with_table(|t| t.use_fixed(fixed))) {
            Some(()) => Ok(()),
            None => ctx.raise(abi::TYPE),
        }
    }

    fn lumen_d1_check(ctx, r, a, b, c, imm) {
        let fits = match b {
            abi::CHECK_TEXT => r.peek(a, |v| v.is_text()),
            abi::CHECK_OBJECT => {
                let shape = r.peek(a, |v| v.with_table(|t| t.instance_shape().cloned())).flatten();
                shape.is_some_and(|shape| {
                    ctx.constant(imm).with_table(|list| {
                        shape.names.len() >= list.items.len()
                            && list.items.iter().zip(shape.names.iter()).all(|(x, y)| x.same(y) || ctx.identical(x, y))
                    }) == Some(true)
                })
            }
            _ => false,
        };
        if fits { Ok(()) } else { ctx.raise(abi::TYPE) }
    }

    fn lumen_d1_get_slot(ctx, r, a, b, c, imm) {
        let name = ctx.constant(imm);
        if let Some(v) = r.peek(b, |on| on.with_table(|t| t.slot(c as usize, name))).flatten() {
            r.set(a, v);
            return Ok(());
        }
        let value = ctx.t_field(&r.get(b), name, false)?;
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_set_slot(ctx, r, a, b, c, imm) {
        let name = ctx.constant(imm);
        let value = r.get(a);
        if !(value.is_nil() && ctx.rules().has(Rules::NIL_REMOVES)) {
            if let Some(Ok(old)) = r.peek(b, |on| on.with_table(|t| t.set_slot(c as usize, name, value.clone()))) {
                drop(old);
                return Ok(());
            }
        }
        ctx.set_field(&r.get(b), name, value)
    }

    fn lumen_d1_append(ctx, r, a, b, c, imm) {
        let mut values = r.list(ctx, b, c)?;
        if imm != 0 { take_pack(ctx, &mut values)?; }
        ctx.t_append(&r.get(a), values)
    }

    fn lumen_d1_extend(ctx, r, a, b, c, imm) {
        ctx.t_extend(&r.get(a), &r.get(b))
    }

    fn lumen_d1_get_prototype(ctx, r, a, b, c, imm) {
        r.set(a, ctx.t_get_prototype(&r.get(b)));
        Ok(())
    }

    fn lumen_d1_set_prototype(ctx, r, a, b, c, imm) {
        ctx.t_set_prototype(&r.get(a), r.get(b))
    }

    fn lumen_d1_new_class(ctx, r, a, b, c, imm) {
        let bases = r.list(ctx, b, c)?;
        let class = ctx.t_new_class(ctx.constant(imm).clone(), &bases)?;
        r.set(a, class);
        Ok(())
    }

    fn lumen_d1_accessor(ctx, r, a, b, c, imm) {
        ctx.t_accessor(&r.get(a), &r.get(b), r.get(c), imm & 1 != 0)?;
        if imm & abi::ACCESSOR_HIDDEN != 0 { ctx.t_hide(&r.get(a), &r.get(b), true)?; }
        Ok(())
    }

    fn lumen_d1_define(ctx, r, a, b, c, imm) {
        ctx.t_define(&r.get(a), &r.get(b), r.get(c), imm != 0)
    }

    fn lumen_d1_instance_of(ctx, r, a, b, c, imm) {
        let yes = ctx.instance_of(&r.get(b), &r.get(c))?;
        r.set(a, Value::bool(yes));
        Ok(())
    }

    fn lumen_d1_copy_value(ctx, r, a, b, c, imm) {
        let value = ctx.t_copy_value(&r.get(b), 0)?;
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_new_filled(ctx, r, a, b, c, imm) {
        let count = ctx.to_int(&r.get(b))?;
        let element = ctx.constant(imm).clone();
        let list = ctx.t_filled(abi::LIST, count, &element)?;
        r.set(a, list);
        Ok(())
    }

    fn lumen_d1_new_repeated(ctx, r, a, b, c, imm) {
        let count = ctx.to_int(&r.get(b))?;
        let list = ctx.t_filled(imm, count, &r.get(c))?;
        r.set(a, list);
        Ok(())
    }

    fn lumen_d1_set_run(ctx, r, a, b, c, imm) {
        let mut values = r.list(ctx, b, c)?;
        if imm & abi::OPEN_PACK != 0 { take_pack(ctx, &mut values)?; }
        ctx.t_set_run(&r.get(a), i64::from(imm & !abi::OPEN_PACK), values)
    }

    fn lumen_d1_iterate(ctx, r, a, b, c, imm) {
        let iterator = ctx.iterate(&r.get(b), imm)?;
        r.set(a, iterator);
        if c != 0 {
            let range = r.peek(a, |it| ctx.t_take_range(it));
            if let Some(range) = range {
                for (i, n) in range.into_iter().enumerate() { r.set(c - 1 + i as u32, Value::int(n)); }
                r.set(a, Value::HOLE);
            }
        }
        Ok(())
    }

    fn lumen_d1_next(ctx, r, a, b, c, imm) {
        match ctx.advance(&r.get(b))? {
            Some(v) => {
                r.set(a, v);
                r.set(c, Value::bool(true));
            }
            None => {
                r.set(a, Value::NIL);
                r.set(c, Value::bool(false));
            }
        }
        Ok(())
    }

    fn lumen_d1_for_in_prep(ctx, r, a, b, c, imm) {
        let generator = r.get(a);
        if ctx.t_is_iterator(&generator) { return Ok(()); }
        if generator.table_kind().is_some() {
            if let Some(h) = ctx.hook(&generator, Hook::Iterate) {
                let triple = ctx.call_values(&h, vec![generator])?;
                for i in 0..3 { r.set(a + i as u32, triple.get(i).cloned().unwrap_or(Value::NIL)); }
                return Ok(());
            }
        }
        if ctx.is_callable(&generator) { return Ok(()); }
        let iterator = ctx.iterate(&generator, 3)?;
        r.set(a, iterator);
        r.set(a + 1, Value::NIL);
        r.set(a + 2, Value::NIL);
        Ok(())
    }

    fn lumen_d1_for_in_next(ctx, r, a, b, c, imm) {
        let generator = r.get(a);
        let want = b.max(1);
        if ctx.t_is_iterator(&generator) {
            let (first, second) = match ctx.t_step_any(&generator)? {
                None => (Value::NIL, Value::NIL),
                Some(Yield::One(v)) if !super::super::library::strict_calls(ctx) || v.table_kind() != Some(abi::TUPLE) => (v, Value::NIL),
                Some(Yield::Pair(k, v)) => (k, v),
                Some(rest) => {
                    let values = match rest { Yield::One(v) => ctx.collect(&v)?, Yield::Many(vs) => vs, Yield::Pair(k, v) => vec![k, v] };
                    for i in 0..want { r.set(a + 3 + i, values.get(i as usize).cloned().unwrap_or(Value::NIL)); }
                    return Ok(());
                }
            };
            r.set(a + 3, first);
            if want > 1 { r.set(a + 4, second); }
            for i in 2..want { r.set(a + 3 + i, Value::NIL); }
            return Ok(());
        }
        if let Some(pair) = ctx.native_step(&generator, &r.get(a + 1), &r.get(a + 2))? {
            let (key, value) = pair.unwrap_or((Value::NIL, Value::NIL));
            if !key.is_nil() { r.set(a + 2, key.clone()); }
            r.set(a + 3, key);
            if want > 1 { r.set(a + 4, value); }
            for i in 2..want { r.set(a + 3 + i, Value::NIL); }
            return Ok(());
        }
        let values = ctx.call_values(&generator, vec![r.get(a + 1), r.get(a + 2)])?;
        if let Some(first) = values.first().filter(|v| !v.is_nil()) { r.set(a + 2, first.clone()); }
        for i in 0..want {
            r.set(a + 3 + i, values.get(i as usize).cloned().unwrap_or(Value::NIL));
        }
        Ok(())
    }

    fn lumen_d1_unpack(ctx, r, a, b, c, imm) {
        let values = ctx.collect(&r.get(b))?;
        let count = c as usize;
        let given = values.len();
        let at = |i: usize| values.get(i).cloned().unwrap_or(Value::NIL);
        match imm {
            0 => for i in 0..count { r.set(a + i as u32, at(i)); },
            1 => {
                if given != count {
                    let sequence = matches!(r.get(b).table_kind(), Some(abi::LIST | abi::TUPLE));
                    let (variant, second) = if given < count {
                        (abi::MSG_UNPACK_SHORT, alloc::format!("{given}"))
                    } else {
                        (abi::MSG_UNPACK_LONG, if sequence { alloc::format!(", got {given}") } else { alloc::string::String::new() })
                    };
                    let operands = vec![alloc::format!("{count}"), second];
                    return ctx.raise_with(abi::UNPACK_COUNT, variant, operands);
                }
                for i in 0..count { r.set(a + i as u32, at(i)); }
            }
            _ => {
                let star = imm as usize - 2;
                if star >= count { return ctx.raise(abi::MALFORMED); }
                let fixed = count - 1;
                if given < fixed {
                    let operands = vec![alloc::format!("at least {fixed}"), alloc::format!("{given}")];
                    return ctx.raise_with(abi::UNPACK_COUNT, abi::MSG_UNPACK_SHORT, operands);
                }
                let tail = fixed - star;
                let mut rest = Vec::new();
                if rest.try_reserve_exact(given - fixed).is_err() { return ctx.exhausted(); }
                rest.extend(values[star..given - tail].iter().cloned());
                for i in 0..star { r.set(a + i as u32, at(i)); }
                r.set(a + star as u32, ctx.new_list(abi::LIST, rest)?);
                for i in 0..tail { r.set(a + (star + 1 + i) as u32, at(given - tail + i)); }
            }
        }
        Ok(())
    }

    fn lumen_d1_close_iterator(ctx, r, a, b, c, imm) {
        if imm == 1 {
            let (result, called) = ctx.t_close_result(&r.get(a))?;
            r.set(b, result);
            r.set(c, Value::bool(called));
            return Ok(());
        }
        ctx.t_close(&r.get(a))
    }
}
