//! Sorting lists: by a function that compares, by keys, or in the order of the language.
use super::super::text::{ordered_text, plain_order};
use super::copies::{joined, Source};
use super::*;
use lumen_common::integer::IntegerBuffer;
use lumen_common::sort::{apply_order, digits_order, try_order, try_sort_by};

#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    let list = arg(args, 0);
    match id {
        I::ListSort => {
            if list.table_kind().is_none() { return ctx.bad_argument(1, "table", args.first()); }
            if let Some(c) = opt(args, 1) {
                if !ctx.is_callable(c) { return ctx.bad_argument(2, "function", Some(c)); }
            }
            let items = if ctx.rules().has(Rules::DISTINCT_NULL) { snapshot_holes(ctx, &list)? } else { snapshot(ctx, &list)? };
            let before = items.len();
            let sorted = sorted_values(ctx, items, args.get(1), args.get(2), args.get(3))?;
            put_back(ctx, &list, sorted, before)
        }
        I::ListSorted => {
            let sorted = sorted_values(ctx, snapshot(ctx, &list)?, args.get(1), args.get(2), args.get(3))?;
            sequence(ctx, sorted)
        }
        I::SortValues => {
            if read_items(&list, |items| items.iter().any(Value::is_empty)) != Some(false) {
                return ctx.new_list(abi::LIST, compared(ctx, snapshot_holes(ctx, &list)?).0);
            }
            joined(ctx, abi::LIST, |f| f(Source::all(&list)))
        }
        I::SortPlaces => {
            let count = int_arg(ctx, args, 0)?;
            let mut out = Vec::new();
            reserve(ctx, &mut out, usize::try_from(count).unwrap_or(0).saturating_mul(2))?;
            out.extend((0..count).map(|n| int_out(ctx, n)));
            out.extend((0..count).map(|_| int_out(ctx, 0)));
            ctx.new_list(abi::LIST, out)
        }
        I::SortDone => {
            let sorted = done(ctx, args);
            // The registers of the sort can hold both lists for long.
            for used in args.iter().skip(1).take(2) { with_items(used, core::mem::take); }
            sorted
        }
        I::ListSortPaired => sort_paired(ctx, args),
        _ => ctx.raise(UNSUPPORTED),
    }
}

/// The values that a sort compares, and how many absent elements and holes come after them.
fn compared(ctx: &Context, mut items: Vec<Value>) -> (Vec<Value>, [usize; 2]) {
    let mut rest = [0; 2];
    if ctx.rules().has(Rules::DISTINCT_NULL) {
        items.retain(|v| {
            rest[0] += usize::from(v.is_nil());
            rest[1] += usize::from(v.tag() == abi::HOLE);
            !v.is_nil() && v.tag() != abi::HOLE
        });
    }
    (items, rest)
}

fn add_absent(ctx: &Context, out: &mut Vec<Value>, [nils, holes]: [usize; 2]) -> Res<()> {
    reserve(ctx, out, nils + holes)?;
    out.extend((0..nils).map(|_| Value::NIL));
    out.extend((0..holes).map(|_| Value::HOLE));
    Ok(())
}

/// Have `sorted` in place of the first `before` elements. What a comparison added stays behind them.
fn put_back(ctx: &Context, list: &Value, mut sorted: Vec<Value>, before: usize) -> Res<Value> {
    let whole = list.with_borrowed(|items| (items.len() <= before).then(|| items.exchange_all(core::mem::take(&mut sorted))));
    let old: Vec<Value> = match whole {
        Some(old) => old,
        None => on_list(ctx, list, |items| Ok(if items.len() <= before {
            core::mem::replace(items, sorted)
        } else {
            items.splice(..before, sorted).collect()
        }))?,
    };
    drop(old);
    Ok(list.clone())
}

/// `(list, values, places, first, length)`: see [`Intrinsic::SortDone`].
fn done(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (list, values, places) = (arg(args, 0), arg(args, 1), arg(args, 2));
    let (first, length) = (int_arg(ctx, args, 3)?, int_arg(ctx, args, 4)?);
    let (first, length) = (first.max(0) as usize, length.max(0) as usize);
    if places.is_nil() {
        let out = with_items(&values, core::mem::take).unwrap_or_default();
        return finished(ctx, &list, out, length);
    }
    let mut order = Vec::new();
    let count = read_items(&values, <[Value]>::len).unwrap_or(0);
    reserve(ctx, &mut order, count)?;
    read_items(&places, |items| order.extend(items.iter().skip(first).take(count).filter_map(|v| usize::try_from(v.as_index()?).ok().filter(|&at| at < count))));
    if order.len() != count { return ctx.raise(abi::MALFORMED); }
    if !list.is_nil() {
        // The list still has the same elements, so they only move.
        let same = read_items(&list, |items| read_items(&values, |sorted| items.len() == length && items.iter().zip(sorted).all(|(a, b)| a.word() == b.word())));
        if count == length && same.flatten() == Some(true) && list.permute(|items| apply_order(items, &mut order)).is_some() { return Ok(list); }
    }
    let mut out = Vec::new();
    reserve(ctx, &mut out, length)?;
    read_items(&values, |items| out.extend(order.iter().map(|&at| items[at].clone())));
    finished(ctx, &list, out, length)
}

/// Give `list`, or without one a new list, the sorted values of a list that had `length` elements.
fn finished(ctx: &Context, list: &Value, mut out: Vec<Value>, length: usize) -> Res<Value> {
    let absent = length.saturating_sub(out.len());
    if list.is_nil() {
        add_absent(ctx, &mut out, [absent, 0])?;
        return sequence(ctx, out);
    }
    let holes = if absent == 0 { 0 } else {
        read_items(list, |items| items.iter().take(length).filter(|v| v.tag() == abi::HOLE).count()).unwrap_or(0).min(absent)
    };
    add_absent(ctx, &mut out, [absent - holes, holes])?;
    put_back(ctx, list, out, length)
}

/// The values in order. The comparator returns a number (negative, zero or
/// positive) or, where that is no number, whether its first argument comes first. Equal elements keep
/// their order, also when reversed. A failing comparator leaves the input unchanged.
pub(super) fn sorted_values(
    ctx: &Context, items: Vec<Value>, comparator: Option<&Value>, key: Option<&Value>, reverse: Option<&Value>,
) -> Res<Vec<Value>> {
    let comparator = comparator.filter(|c| !c.is_nil());
    let key = key.filter(|k| !k.is_nil());
    let reverse = match reverse { Some(r) => ctx.truthy(r)?, None => false };
    let textual = ctx.rules().has(Rules::ORDERS_BY_TEXT) && comparator.is_none() && key.is_none();
    let (mut out, absent) = compared(ctx, items);
    if key.is_none() && (comparator.is_some() || in_order(ctx, &mut out, textual, reverse)) {
        if let Some(comparator) = comparator { order(ctx, &mut out, comparator, reverse)?; }
    } else if key.is_some() || textual {
        let mut keys = Vec::new();
        reserve(ctx, &mut keys, out.len())?;
        for item in &out {
            keys.push(match key {
                Some(f) => call_with(ctx, f, core::slice::from_ref(item))?,
                // A text shows as itself.
                None if is_plain_text(item) => item.clone(),
                None => {
                    let s = ctx.display(item, false)?;
                    ctx.new_text(&s)?
                }
            });
        }
        let mut order = match comparator {
            Some(f) => try_order(out.len(), |a, b| {
                let (a, b) = if reverse { (b, a) } else { (a, b) };
                first(ctx, call_with(ctx, f, &[out[b].clone(), out[a].clone()])?)
            })?,
            None => try_order(out.len(), |a, b| goes_after(ctx, &keys[a], &keys[b], reverse))?,
        };
        apply_order(&mut out, &mut order);
    } else {
        try_sort_by(&mut out, |a, b| goes_after(ctx, a, b, reverse))?;
    }
    add_absent(ctx, &mut out, absent)?;
    Ok(out)
}

/// Whether `a` goes after `b` in the order of the language.
fn goes_after(ctx: &Context, a: &Value, b: &Value, reverse: bool) -> Res<bool> {
    let (a, b) = if reverse { (b, a) } else { (a, b) };
    if strict_calls(ctx) { ctx.compare(CMP_LT, b, a) } else { ctx.compare(CMP_GT, a, b) }
}

/// Sort values that are all texts or all numbers of one kind, which compare without running code. False, with nothing
/// done, for others.
fn in_order(ctx: &Context, items: &mut [Value], textual: bool, reverse: bool) -> bool {
    let turn = |order: core::cmp::Ordering| if reverse { order.reverse() } else { order };
    let Some(tag) = items.first().map(Value::tag) else { return true };
    if items.iter().all(|v| ordered_text(ctx, v)) {
        items.sort_by(|a, b| turn(plain_order(ctx, a, b).unwrap_or(core::cmp::Ordering::Equal)));
        return true;
    }
    if items.iter().any(|v| v.tag() != tag) { return false; }
    match tag {
        abi::NUM if textual => {
            let whole = |v: &Value| v.as_num().and_then(IntegerBuffer::exact_value);
            if items.iter().any(|v| whole(v).is_none()) { return false; }
            items.sort_by_cached_key(|v| digits_order(whole(v).unwrap_or(0)));
        }
        abi::NUM => {
            if items.iter().any(|v| v.as_num().is_none_or(f64::is_nan)) { return false; }
            items.sort_by(|a, b| turn(a.as_num().partial_cmp(&b.as_num()).unwrap_or(core::cmp::Ordering::Equal)));
        }
        abi::INT | abi::INT32 if !textual => items.sort_by(|a, b| turn((a.word().bits as i64).cmp(&(b.word().bits as i64)))),
        _ => return false,
    }
    true
}

/// Whether the result of a comparison tells that its first argument comes first.
fn first(ctx: &Context, result: Value) -> Res<bool> {
    if let Some(x) = result.as_num() { return Ok(x < 0.0); }
    if ctx.rules().has(Rules::COERCES_TO_NUMBER) {
        return Ok(ctx.arith(ARITH_SUB, &result, &Value::num(0.0))?.as_num().is_some_and(|x| x < 0.0));
    }
    ctx.truthy(&result)
}

/// Sort by what the comparator says.
fn order(ctx: &Context, items: &mut [Value], comparator: &Value, reverse: bool) -> Res<()> {
    if accepted(ctx, comparator, 2) == 2 {
        let done = ctx.repeated(comparator, &Value::NIL, 2, |calls| {
            try_sort_by(&mut *items, |a, b| {
                let (a, b) = if reverse { (b, a) } else { (a, b) };
                first(ctx, calls.call(&[b, a])?)
            })
        });
        if let Some(done) = done { return done; }
    }
    try_sort_by(items, |a, b| {
        let (a, b) = if reverse { (b, a) } else { (a, b) };
        first(ctx, call_with(ctx, comparator, &[b.clone(), a.clone()])?)
    })
}

/// `(keys, items, compare)`: see [`Intrinsic::ListSortPaired`].
fn sort_paired(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (keys, items, compare) = (arg(args, 0), arg(args, 1), arg(args, 2));
    let mut key_list = snapshot(ctx, &keys)?;
    let mut item_list = if items.is_nil() { Vec::new() } else { snapshot(ctx, &items)? };
    let count = key_list.len();
    if !items.is_nil() && item_list.len() < count { return ctx.raise(BOUNDS); }
    let mut order = try_order(count, |a, b| {
        let (a, b) = (&key_list[a], &key_list[b]);
        if compare.is_nil() { return ctx.compare(CMP_LT, b, a); }
        let r = ctx.call_free(&compare, alloc::vec![b.clone(), a.clone()])?;
        Ok(ctx.to_num(&r)? < 0.0)
    })?;
    if !items.is_nil() {
        let mut order = order.clone();
        apply_order(&mut item_list[..count], &mut order);
        on_list(ctx, &items, |held| { for (slot, v) in held.iter_mut().zip(item_list).take(count) { *slot = v; } Ok(()) })?;
    }
    apply_order(&mut key_list, &mut order);
    on_list(ctx, &keys, |held| { for (slot, v) in held.iter_mut().zip(key_list) { *slot = v; } Ok(()) })?;
    Ok(Value::NIL)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;
    use alloc::string::String;
    use alloc::vec;

    const TEXTUAL: Rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
        .with(Rules::DISTINCT_NULL).with(Rules::ORDERS_BY_TEXT).with(Rules::DOUBLE_NUMBERS);

    fn shown(ctx: &Context, items: &[Value]) -> Vec<String> {
        items.iter().map(|v| if v.tag() == abi::HOLE { "hole".into() } else { ctx.display(v, false).unwrap() }).collect()
    }

    #[test]
    fn reversed_order_keeps_equal_elements_in_place() {
        with_names(Rules::default(), &[], |ctx| {
            // The same numbers of two kinds, which tell equal elements apart.
            let items = vec![Value::int(1), Value::num(2.0), Value::num(1.0), Value::int(2)];
            let sorted = sorted_values(ctx, items, None, None, Some(&Value::bool(true))).unwrap();
            assert_eq!(sorted.iter().map(Value::tag).collect::<Vec<_>>(), [abi::NUM, abi::INT, abi::INT, abi::NUM]);
        });
    }

    #[test]
    fn absent_values_come_last_and_holes_after_them() {
        with_names(TEXTUAL, &[], |ctx| {
            let items = vec![Value::HOLE, Value::num(3.0), Value::NIL, Value::num(1.0), Value::num(2.0)];
            let sorted = sorted_values(ctx, items, None, None, None).unwrap();
            assert_eq!(sorted.iter().map(Value::tag).collect::<Vec<_>>(), [abi::NUM, abi::NUM, abi::NUM, abi::NIL, abi::HOLE]);
            assert_eq!(shown(ctx, &sorted[..3]), ["1", "2", "3"]);
        });
    }

    #[test]
    fn numbers_and_texts_are_in_the_order_of_their_texts() {
        with_names(TEXTUAL, &[], |ctx| {
            let sorted = |items: Vec<Value>| shown(ctx, &sorted_values(ctx, items, None, None, None).unwrap());
            let numbers = |items: &[f64]| items.iter().map(|&x| Value::num(x)).collect::<Vec<_>>();
            assert_eq!(sorted(numbers(&[10.0, 9.0, 1.0, -2.0, -10.0, 100.0])), ["-10", "-2", "1", "10", "100", "9"]);
            assert_eq!(sorted(numbers(&[10.0, 9.5, 1.0])), ["1", "10", "9.5"]);
            let mut mixed = numbers(&[10.0, 9.0]);
            mixed.push(ctx.new_text("1b").unwrap());
            assert_eq!(sorted(mixed), ["10", "1b", "9"]);
            let texts = ["b", "a longer text than fits in a word", "a", "\u{ffff}", "\u{10000}"].map(|t| ctx.new_text(t).unwrap());
            assert_eq!(sorted(texts.to_vec()), ["a", "a longer text than fits in a word", "b", "\u{10000}", "\u{ffff}"]);
        });
    }

    #[test]
    fn numbers_are_in_the_order_of_their_values() {
        with_names(Rules::default(), &[], |ctx| {
            let sorted = |items: &[f64], reverse: bool| {
                let items = items.iter().map(|&x| Value::num(x)).collect();
                sorted_values(ctx, items, None, None, Some(&Value::bool(reverse))).unwrap().iter().filter_map(Value::as_num).collect::<Vec<_>>()
            };
            assert_eq!(sorted(&[10.0, 9.0, -1.5, 100.0], false), [-1.5, 9.0, 10.0, 100.0]);
            assert_eq!(sorted(&[10.0, 9.0, -1.5, 100.0], true), [100.0, 10.0, 9.0, -1.5]);
            let zeros = sorted(&[0.0, -0.0, -1.0], false);
            assert_eq!(zeros.iter().map(|x| x.is_sign_negative()).collect::<Vec<_>>(), [true, false, true]);
        });
    }

    /// End a sort of `list` whose values are to go in the order `places`.
    fn end(ctx: &Context, list: &Value, values: &Value, places: &[usize], length: i64) -> Value {
        let mut order: Vec<_> = places.iter().map(|_| Value::num(0.0)).collect();
        order.extend(places.iter().map(|&at| Value::num(at as f64)));
        let order = ctx.new_list(abi::LIST, order).unwrap();
        call(ctx, Intrinsic::SortDone, &[list.clone(), values.clone(), order, Value::int(places.len() as i64), Value::int(length)]).unwrap()
    }

    #[test]
    fn a_sort_that_moved_the_values_themselves_needs_no_places() {
        with_names(TEXTUAL, &[], |ctx| {
            let made = |items: &[Value]| ctx.new_list(abi::LIST, items.to_vec()).unwrap();
            let tags = |list: &Value| read_items(list, |v| v.iter().map(Value::tag).collect::<Vec<_>>()).unwrap();
            let list = made(&[Value::num(2.0), Value::NIL, Value::bool(true)]);
            for into in [list.clone(), Value::NIL] {
                let sorted = made(&[Value::bool(true), Value::num(2.0)]);
                let out = call(ctx, Intrinsic::SortDone, &[into.clone(), sorted.clone(), Value::NIL, Value::int(0), Value::int(3)]).unwrap();
                assert_eq!((out.same(&list), tags(&out)), (!into.is_nil(), vec![abi::BOOL, abi::NUM, abi::NIL]));
                assert!(tags(&sorted).is_empty());
            }
        });
    }

    #[test]
    fn the_end_of_a_sort_moves_what_the_list_holds() {
        with_names(TEXTUAL, &[], |ctx| {
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = || object.payload().unwrap().strong();
            let made = |items: &[Value]| ctx.new_list(abi::LIST, items.to_vec()).unwrap();
            let values = |list: &Value| call(ctx, Intrinsic::SortValues, core::slice::from_ref(list)).unwrap();
            let tags = |list: &Value| read_items(list, |v| v.iter().map(Value::tag).collect::<Vec<_>>()).unwrap();

            let list = made(&[object.clone(), Value::num(2.0), Value::bool(true)]);
            let compared = values(&list);
            let before = owners();
            assert!(end(ctx, &list, &compared, &[2, 1, 0], 3).same(&list));
            // The list of the compared values gave up its own.
            assert_eq!((tags(&list), owners()), (vec![abi::BOOL, abi::NUM, object.tag()], before - 1));

            // Absent elements are not compared.
            let list = made(&[Value::NIL, object.clone(), Value::HOLE, Value::num(2.0)]);
            let compared = values(&list);
            assert_eq!(tags(&compared), [object.tag(), abi::NUM]);
            let again = values(&list);
            end(ctx, &list, &compared, &[1, 0], 4);
            assert_eq!(tags(&list), [abi::NUM, object.tag(), abi::NIL, abi::HOLE]);
            assert_eq!(tags(&end(ctx, &Value::NIL, &again, &[1, 0], 4)), [abi::NUM, object.tag(), abi::NIL, abi::NIL]);
            assert_eq!((tags(&compared), tags(&again)), (vec![], vec![]));

            // What a comparison added stays, and what it changed does not.
            let list = made(&[Value::num(2.0), Value::num(1.0)]);
            let compared = values(&list);
            on_list(ctx, &list, |items| { items[0] = Value::bool(true); items.push(Value::bool(false)); Ok(()) }).unwrap();
            end(ctx, &list, &compared, &[1, 0], 2);
            assert_eq!(read_items(&list, |v| v.iter().map(Value::as_num).collect::<Vec<_>>()).unwrap(), [Some(1.0), Some(2.0), None]);
        });
    }

    #[test]
    fn places_have_room_for_a_second_order() {
        with_names(TEXTUAL, &[], |ctx| {
            let places = call(ctx, Intrinsic::SortPlaces, &[Value::num(3.0)]).unwrap();
            assert_eq!(read_items(&places, |v| v.iter().filter_map(Value::as_num).collect::<Vec<_>>()).unwrap(), [0.0, 1.0, 2.0, 0.0, 0.0, 0.0]);
        });
    }
}
