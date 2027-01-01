#[cfg(feature = "aot-lib-sort")]
use super::sorts::sorted_values;
use super::*;
use super::super::table::Cursor;

#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg(feature = "aot-lib-iteration")]
#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    let subject = arg(args, 0);
    match id {
        I::Range => range(ctx, args),
        I::Enumerate => {
            let start = match opt_int(ctx, args, 1)? {
                Some(s) => s,
                None => i64::from(ctx.rules().index() == crate::aot_abi::ONE_BASED),
            };
            new_cursor(ctx, Cursor::enumerate(ctx.iterate(&subject, 3)?, start))
        }
        I::Zip => new_cursor(ctx, Cursor::zip(iterators(ctx, args)?)),
        I::Map => {
            let sources = iterators(ctx, args.get(1..).unwrap_or(&[]))?;
            new_cursor(ctx, Cursor::map(subject, sources))
        }
        I::Filter => {
            let source = ctx.iterate(&arg(args, 1), 3)?;
            new_cursor(ctx, Cursor::filter(opt(args, 0).cloned(), source))
        }
        I::Reversed => {
            let mut items = snapshot(ctx, &subject)?;
            items.reverse();
            new_cursor(ctx, Cursor::reversed(items))
        }
        #[cfg(feature = "aot-lib-sort")]
        I::Sorted => {
            let sorted = sorted_values(ctx, snapshot(ctx, &subject)?, args.get(1), args.get(2), args.get(3))?;
            sequence(ctx, sorted)
        }
        I::Any | I::All => {
            let want = id == I::Any;
            let it = ctx.iterate(&subject, 3)?;
            while let Some(v) = ctx.advance(&it)? {
                if ctx.truthy(&v)? == want { return Ok(Value::bool(want)); }
            }
            Ok(Value::bool(!want))
        }
        I::Sum => super::lists::sum(ctx, &snapshot(ctx, &subject)?, args.get(1)),
        I::NextEntry => next_entry(ctx, &subject, opt(args, 1)),
        I::Pairs if strict_calls(ctx) => {
            if subject.table_kind().is_none() { return ctx.bad_argument(1, "table", args.first()); }
            give_all(ctx, [ctx.iterate(&subject, 2)?, Value::NIL, Value::NIL])
        }
        I::Pairs => give_all(ctx, [Value::plain(Word::native(Intrinsic::Next as u32)), subject, Value::NIL]),
        I::IndexedPairs => {
            if strict_calls(ctx) && subject.table_kind().is_none() { return ctx.bad_argument(1, "table", args.first()); }
            give_all(ctx, [Value::plain(Word::native(Intrinsic::IndexStep as u32)), subject, int_out(ctx, 0)])
        }
        I::IndexStep => index_step(ctx, &subject, int_arg(ctx, args, 1)?),
        I::ToTuple => ctx.new_list(abi::TUPLE, snapshot(ctx, &subject)?),
        I::Iterator => ctx.iterate(&subject, 3),
        I::Next if !is_iterator(&subject) => next_entry(ctx, &subject, opt(args, 1)),
        I::Next => match { drop(ctx.state().returned.take()); ctx.advance(&subject)? } {
            Some(v) => Ok(v),
            None => match args.get(1) {
                Some(d) => Ok(d.clone()),
                None if ctx.state().module.errors.iter().any(|(code, _)| *code == abi::STOPPED) => ctx.raise(abi::STOPPED),
                None => ctx.raise(MISSING),
            },
        },
        _ => ctx.raise(UNSUPPORTED),
    }
}

fn iterators(ctx: &Context, sources: &[Value]) -> Res<Vec<Value>> {
    let mut out = Vec::new();
    reserve(ctx, &mut out, sources.len())?;
    for s in sources { out.push(ctx.iterate(s, 3)?); }
    Ok(out)
}

fn range(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (start, stop, step) = match args.len() {
        0 => return ctx.raise(abi::ARITY),
        1 => (0, int_arg(ctx, args, 0)?, 1),
        2 => (int_arg(ctx, args, 0)?, int_arg(ctx, args, 1)?, 1),
        _ => (int_arg(ctx, args, 0)?, int_arg(ctx, args, 1)?, int_arg(ctx, args, 2)?),
    };
    if step == 0 { return ctx.raise(abi::DOMAIN); }
    new_cursor(ctx, Cursor::range(start, stop, step))
}

/// The entry after `key` in iteration order, or the first without a key.
/// Leaves key and value in the pack.
fn next_entry(ctx: &Context, table: &Value, key: Option<&Value>) -> Res<Value> {
    match ctx.t_next_pair(table, key.unwrap_or(&Value::NIL))? {
        Some(Some((k, v))) => return give_all(ctx, [k, v]),
        Some(None) => return give_all(ctx, [Value::NIL]),
        None => {}
    }
    let it = ctx.iterate(table, 2)?;
    let mut seen = key.is_none();
    while let Some(item) = ctx.advance(&it)? {
        let (k, v) = match with_items(&item, |p| (p.len() >= 2).then(|| (p[0].clone(), p[1].clone()))).flatten() {
            Some(pair) => pair,
            None => return ctx.bad_argument(1, "table", Some(table)),
        };
        if seen { return give_all(ctx, [k, v]); }
        seen = key.is_some_and(|wanted| ctx.identical(&k, wanted));
    }
    if !seen { return ctx.detail(abi::DOMAIN, "invalid key to 'next'"); }
    give_all(ctx, [Value::NIL])
}

fn is_iterator(v: &Value) -> bool {
    #[cfg(feature = "aot-fiber")]
    if super::super::fiber::fiber_receiver(v) == Some(abi::ON_FIBER) { return true; }
    v.payload().is_some_and(|p| matches!(p.borrow().kind, Kind::Dynamic(Object::Iterator(_))))
}

/// The positional index after `i` and its element, or nothing.
fn index_step(ctx: &Context, table: &Value, i: i64) -> Res<Value> {
    match index_after(ctx, table, i)? {
        Some((next, v)) => give_all(ctx, [next, v]),
        None => give_all(ctx, [Value::NIL]),
    }
}

fn index_after(ctx: &Context, table: &Value, i: i64) -> Res<Option<(Value, Value)>> {
    let next = i.saturating_add(1);
    // The sequence part of any table holds the integer keys it covers; the rest are looked up.
    let found = table.read_table(|t| (matches!(t.kind, abi::LIST | abi::TUPLE), position(ctx, next, t.items.len()).map(|p| t.items[p].clone())));
    let item = match found {
        Some((true, item)) => item,
        Some((false, Some(item))) => Some(item),
        _ => ctx.raw_get(table, &Value::int(next))?,
    };
    Ok(item.filter(|v| !v.is_empty()).map(|v| (int_out(ctx, next), v)))
}

impl Context {
    /// A step of a loop over the step functions `pairs` and `ipairs` give, taken without calling
    /// them: the next key and value, or `Some(None)` at the end. `None` for any other generator.
    pub(in crate::managed::dynamic) fn native_step(&self, generator: &Value, state: &Value, control: &Value) -> Res<Option<Option<(Value, Value)>>> {
        if generator.tag() != abi::NATIVE { return Ok(None); }
        match Intrinsic::from_id(generator.word().bits as u32) {
            Some(Intrinsic::Next) if !is_iterator(state) => self.t_next_pair(state, control),
            Some(Intrinsic::IndexStep) => match control.as_index() {
                Some(i) => index_after(self, state, i).map(Some),
                None => Ok(None),
            },
            _ => Ok(None),
        }
    }
}
