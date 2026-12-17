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
fn take_pack(ctx: &Context, into: &mut Vec<Value>) -> Res<()> {
    let pack = core::mem::take(&mut *ctx.state().pack.borrow_mut());
    for v in pack { ctx.push(into, v)?; }
    Ok(())
}

service! {
    fn lumen_d1_get_index(ctx, r, a, b, c, imm) {
        if let Some(v) = r.peek(b, |on| r.peek(c, |key| ctx.t_item(on, key).or_else(|| ctx.t_entry(on, key)))) {
            r.set(a, v);
            return Ok(());
        }
        let value = ctx.get(&r.get(b), &r.get(c))?;
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_set_index(ctx, r, a, b, c, imm) {
        if r.peek(b, |on| r.peek(c, |key| r.peek(a, |v| ctx.t_set_item(on, key, v) || ctx.t_set_entry(on, key, v)))) { return Ok(()); }
        ctx.set(&r.get(b), r.get(c), r.get(a))
    }

    fn lumen_d1_get_field(ctx, r, a, b, c, imm) {
        let name = ctx.constant(imm).clone();
        let value = ctx.t_field(&r.get(b), &name, c == 1)?;
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_get_callee(ctx, r, a, b, c, imm) {
        if let Some(method) = r.peek(b, |on| r.peek(b + 1, |name| ctx.t_library_method(on, name)))? {
            r.set(c, r.get(b));
            r.set(a, method);
            return Ok(());
        }
        let found = ctx.lookup(&r.get(b), &r.get(b + 1))?;
        r.set(a, found.map_or_else(|| r.get(b + 2), super::super::library::unhole));
        Ok(())
    }
    fn lumen_d1_set_field(ctx, r, a, b, c, imm) {
        let name = ctx.constant(imm).clone();
        ctx.set_field(&r.get(b), &name, r.get(a))
    }

    fn lumen_d1_method(ctx, r, a, b, c, imm) {
        let name = ctx.constant(imm).clone();
        let receiver = r.get(b);
        let function = ctx.t_method(&receiver, &name)?;
        r.set(a + 1, receiver);
        r.set(a, function);
        Ok(())
    }

    fn lumen_d1_get_global(ctx, r, a, b, c, imm) {
        if let Some(v) = ctx.global_at_hint(imm) {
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
        let name = ctx.constant(imm).clone();
        let globals = ctx.state().globals.clone();
        ctx.raw_set(&globals, name, r.get(a))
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

    fn lumen_d1_new(ctx, r, a, b, c, imm) {
        let value = match imm {
            abi::LIST | abi::TUPLE | abi::VALUE => ctx.new_list(imm, r.list(ctx, b, c)?)?,
            abi::SET => {
                let set = ctx.new_table(Table::new(abi::SET))?;
                for i in 0..c { ctx.raw_set(&set, r.get(b + i), Value::bool(true))?; }
                set
            }
            abi::MAP | abi::OBJECT | abi::CLASS => {
                let table = ctx.new_table(Table::new(imm))?;
                if table.with_table(|t| t.reserve_entries(c as usize)) != Some(true) { return ctx.exhausted(); }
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
        r.set(a, value);
        Ok(())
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
        ctx.t_accessor(&r.get(a), &r.get(b), r.get(c), imm != 0)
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
