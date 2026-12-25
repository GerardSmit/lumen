//! Appends to the array literal that Lumen IR is building.

use crate::value::Value;

/// Append one value to the array literal `ao` (see [`append_to`]): the common single-element
/// case appends at the packed frontier with one `length` lookup.
#[inline]
pub(crate) fn append_one(ao: &crate::value::Gc, v: Value) {
    let r = ao.borrow_mut().props.push_array_element(v);
    if let Err(v) = r {
        append_to(ao, std::iter::once(v), false);
    }
}

/// Append copies of `run`, which has no holes, to the array literal `ao`: whether that was all it took.
#[cfg(feature = "jit")]
pub(crate) fn append_run(ao: &crate::value::Gc, run: &[crate::value::PackedValue]) -> bool {
    let mut o = ao.borrow_mut();
    let n = match o.props.get("length").map(|p| p.value()) {
        Some(Value::Num(n)) => n as u32,
        _ => 0,
    };
    if !o.props.extend_packed(n, run) {
        return false;
    }
    if let Some(mut pr) = o.props.get_mut("length") {
        pr.set_value(Value::Num(f64::from(n) + run.len() as f64));
    }
    true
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
