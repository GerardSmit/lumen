//! Appends to the array literal that Lumen IR is building.

use crate::value::{PackedValue, Value};

/// Append one value to the array literal `ao` (see [`append_to`]): the common single-element
/// case appends at the packed frontier with one `length` lookup.
#[inline]
pub(crate) fn append_one(ao: &crate::value::Gc, v: Value) {
    let r = ao.borrow_mut().props.push_array_element(v);
    if let Err(v) = r {
        append_to(ao, std::iter::once(v), false);
    }
}

/// Have `add` put elements without holes behind those of the array literal `ao`: whether that was all it took.
fn append_with(ao: &crate::value::Gc, add: impl FnOnce(&mut lumen_vm::table::PackedVec<PackedValue>)) -> bool {
    let mut o = ao.borrow_mut();
    let n = match o.props.get("length").map(|p| p.value()) {
        Some(Value::Num(n)) => n as u32,
        _ => 0,
    };
    let Some(all) = o.props.open_end(n) else { return false };
    add(all);
    let len = all.len();
    if let Some(mut pr) = o.props.get_mut("length") {
        pr.set_value(Value::Num(len as f64));
    }
    true
}

/// Append copies of `run`, which has no holes, to the array literal `ao`: whether that was all it took.
pub(crate) fn append_run(ao: &crate::value::Gc, run: &[PackedValue]) -> bool {
    append_with(ao, |all| all.extend_plain(run))
}

/// Append `items`, which has no holes, to the array literal `ao`.
pub(crate) fn append_words(ao: &crate::value::Gc, items: Vec<PackedValue>) {
    let mut left = Some(items);
    append_with(ao, |all| all.append_plain(left.take().expect("once")));
    if let Some(items) = left {
        append_to(ao, items.into_iter().map(PackedValue::into_value), false);
    }
}

/// Append `items` to the array literal `ao`, then one hole if `hole`.
pub(crate) fn append_to(ao: &crate::value::Gc, items: impl IntoIterator<Item = Value>, hole: bool) {
    let mut o = ao.borrow_mut();
    let mut idx = match o.props.get("length").map(|p| p.value()) {
        Some(Value::Num(n)) => n as usize,
        _ => 0,
    };
    // A run appended at the packed frontier lands in one reservation.
    let items = items.into_iter();
    let items = match u32::try_from(idx) {
        Ok(n) => match o.props.try_extend_elements(n, items) {
            Ok(added) => {
                idx += added;
                None
            }
            Err(items) => Some(items),
        },
        Err(_) => Some(items),
    };
    for v in items.into_iter().flatten() {
        // The literal under construction is an ordinary Array no code has seen: its elements
        // are exactly the dense run appended so far (plus holes), so the next index is the
        // dense frontier (or a bounded hole run past it) — no decimal key, no hashing.
        let prop = crate::value::Property::plain(v);
        let prop = match u32::try_from(idx) {
            Ok(n) => match o.props.try_append_element(n, prop) {
                Ok(()) => {
                    idx += 1;
                    continue;
                }
                Err(p) => match o.props.try_define_dense_element(n, p) {
                    Ok(()) => {
                        idx += 1;
                        continue;
                    }
                    Err(p) => p,
                },
            },
            Err(_) => prop,
        };
        o.props.insert(idx.to_string(), prop);
        idx += 1;
    }
    if hole {
        idx += 1;
    }
    if let Some(mut pr) = o.props.get_mut("length") {
        pr.set_value(Value::Num(idx as f64));
    };
}
