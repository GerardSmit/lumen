//! `Array` methods.

use std::rc::Rc;

use lumen_vm::heap::Gc;

use crate::bind::{ArrayArg, CallableArg};
use crate::obj::Obj;
use crate::ops::{self, err, R};
use crate::runtime::{GdCtx, Runtime};
use crate::types::TypeSpec;
use crate::value::{vt, Value};

/// A value as an element of a typed array of `t` (converted, or an error).
pub fn typed_value(rt: &mut Runtime, v: Value, t: &TypeSpec) -> R<Value> {
    if ops::type_matches(rt, &v, t) {
        return Ok(v);
    }
    if let TypeSpec::Builtin(id) = t {
        if matches!((v.type_id(), *id), (vt::INT, vt::FLOAT) | (vt::FLOAT, vt::INT) | (vt::STRING, vt::STRING_NAME) | (vt::STRING_NAME, vt::STRING)) {
            return ops::convert_to(rt, &v, *id);
        }
    }
    Err(err(format!(
        "Attempted to set a variable of type '{}' into a TypedArray of type '{}'.",
        ops::type_name(&v),
        t.name()
    )))
}

fn check_writable(g: &Gc<Obj>) -> R<()> {
    if ops::with_array(g, |a| a.read_only) {
        return Err(err("Invalid call. Array is read-only."));
    }
    Ok(())
}

fn elem(g: &Gc<Obj>) -> Option<Rc<TypeSpec>> {
    ops::with_array(g, |a| a.elem.clone())
}

fn items(g: &Gc<Obj>) -> Vec<Value> {
    ops::with_array(g, |a| a.items.clone())
}

fn norm(i: i64, n: usize) -> i64 {
    if i < 0 {
        i + n as i64
    } else {
        i
    }
}

fn sort_values(rt: &mut Runtime, xs: &mut [Value]) {
    xs.sort_by(|a, b| {
        let lt = ops::binop(rt, ops::Op::Lt, a, b).map(|v| ops::truthy(&v)).unwrap_or(false);
        let gt = ops::binop(rt, ops::Op::Lt, b, a).map(|v| ops::truthy(&v)).unwrap_or(false);
        if lt {
            std::cmp::Ordering::Less
        } else if gt {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    });
}

/// A deep copy of a value (arrays and dictionaries recursively).
pub fn deep_copy(v: &Value) -> Value {
    match v {
        Value::Array(g) => {
            let (xs, e) = ops::with_array(g, |a| (a.items.clone(), a.elem.clone()));
            ops::new_array(xs.iter().map(deep_copy).collect(), e)
        }
        Value::Dict(g) => {
            let (k, w) = ops::with_dict(g, |d| (d.key.clone(), d.val.clone()));
            let out = ops::new_dict(k, w);
            let Value::Dict(og) = &out else { unreachable!() };
            for (a, b) in ops::dict_entries(g) {
                ops::dict_set(og, deep_copy(&a), deep_copy(&b));
            }
            out
        }
        v => v.clone(),
    }
}

#[lumen_bind::module(name = "Array")]
pub mod array_methods {
    use super::*;

    #[op]
    pub fn size(a: ArrayArg) -> i64 {
        ops::with_array(&a.0, |x| x.items.len() as i64)
    }
    #[op]
    pub fn is_empty(a: ArrayArg) -> bool {
        ops::with_array(&a.0, |x| x.items.is_empty())
    }
    #[op]
    pub fn push_back(rt: &mut GdCtx, a: ArrayArg, value: Value) -> R<()> {
        check_writable(&a.0)?;
        let v = match elem(&a.0) {
            Some(t) => typed_value(rt, value, &t)?,
            None => value,
        };
        ops::with_array_mut(&a.0, |x| x.items.push(v));
        Ok(())
    }
    #[op]
    pub fn append(rt: &mut GdCtx, a: ArrayArg, value: Value) -> R<()> {
        push_back(rt, a, value)
    }
    #[op]
    pub fn push_front(rt: &mut GdCtx, a: ArrayArg, value: Value) -> R<()> {
        check_writable(&a.0)?;
        let v = match elem(&a.0) {
            Some(t) => typed_value(rt, value, &t)?,
            None => value,
        };
        ops::with_array_mut(&a.0, |x| x.items.insert(0, v));
        Ok(())
    }
    #[op]
    pub fn append_array(rt: &mut GdCtx, a: ArrayArg, array: ArrayArg) -> R<()> {
        check_writable(&a.0)?;
        let more = items(&array.0);
        let t = elem(&a.0);
        let mut conv = Vec::with_capacity(more.len());
        for v in more {
            conv.push(match &t {
                Some(t) => typed_value(rt, v, t)?,
                None => v,
            });
        }
        ops::with_array_mut(&a.0, |x| x.items.extend(conv));
        Ok(())
    }
    #[op]
    pub fn assign(rt: &mut GdCtx, a: ArrayArg, array: &Value) -> R<()> {
        check_writable(&a.0)?;
        let more = ops::array_items(array).or_else(|| match array {
            Value::Packed(p) => Some(ops::with_packed(p, |x| x.to_values())),
            _ => None,
        });
        let more = more.unwrap_or_default();
        let t = elem(&a.0);
        let mut conv = Vec::with_capacity(more.len());
        for v in more {
            conv.push(match &t {
                Some(t) => typed_value(rt, v, t)?,
                None => v,
            });
        }
        ops::with_array_mut(&a.0, |x| x.items = conv);
        Ok(())
    }
    #[op]
    pub fn pop_back(a: ArrayArg) -> R<Value> {
        check_writable(&a.0)?;
        Ok(ops::with_array_mut(&a.0, |x| x.items.pop()).unwrap_or_default())
    }
    #[op]
    pub fn pop_front(a: ArrayArg) -> R<Value> {
        check_writable(&a.0)?;
        Ok(ops::with_array_mut(&a.0, |x| if x.items.is_empty() { Value::Nil } else { x.items.remove(0) }))
    }
    #[op]
    pub fn pop_at(rt: &mut GdCtx, a: ArrayArg, position: i64) -> R<Value> {
        check_writable(&a.0)?;
        let n = ops::with_array(&a.0, |x| x.items.len());
        let i = norm(position, n);
        if i < 0 || i as usize >= n {
            rt.engine_error(&format!("Index p_pos = {position} is out of bounds (size() = {n})."), None);
            return Ok(Value::Nil);
        }
        Ok(ops::with_array_mut(&a.0, |x| x.items.remove(i as usize)))
    }
    #[op]
    pub fn insert(rt: &mut GdCtx, a: ArrayArg, position: i64, value: Value) -> R<i64> {
        check_writable(&a.0)?;
        let n = ops::with_array(&a.0, |x| x.items.len());
        let i = norm(position, n);
        if i < 0 || i as usize > n {
            rt.engine_error(&format!("Index p_pos = {position} is out of bounds (size() + 1 = {})." , n + 1), None);
            return Ok(31);
        }
        let v = match elem(&a.0) {
            Some(t) => typed_value(rt, value, &t)?,
            None => value,
        };
        ops::with_array_mut(&a.0, |x| x.items.insert(i as usize, v));
        Ok(0)
    }
    #[op]
    pub fn remove_at(rt: &mut GdCtx, a: ArrayArg, position: i64) -> R<()> {
        check_writable(&a.0)?;
        let n = ops::with_array(&a.0, |x| x.items.len());
        let i = norm(position, n);
        if i < 0 || i as usize >= n {
            rt.engine_error(&format!("Index p_index = {position} is out of bounds (size() = {n})."), None);
            return Ok(());
        }
        ops::with_array_mut(&a.0, |x| x.items.remove(i as usize));
        Ok(())
    }
    #[op]
    pub fn erase(a: ArrayArg, value: &Value) -> R<()> {
        check_writable(&a.0)?;
        let xs = items(&a.0);
        if let Some(i) = xs.iter().position(|x| ops::variant_eq(x, value)) {
            ops::with_array_mut(&a.0, |x| x.items.remove(i));
        }
        Ok(())
    }
    #[op]
    pub fn clear(a: ArrayArg) -> R<()> {
        check_writable(&a.0)?;
        ops::with_array_mut(&a.0, |x| x.items.clear());
        Ok(())
    }
    #[op]
    pub fn has(a: ArrayArg, value: &Value) -> bool {
        items(&a.0).iter().any(|x| ops::variant_eq(x, value))
    }
    #[op]
    pub fn find(a: ArrayArg, what: &Value, #[default(0)] from: i64) -> i64 {
        let xs = items(&a.0);
        let from = norm(from, xs.len()).max(0) as usize;
        xs.iter().enumerate().skip(from).find(|(_, x)| ops::variant_eq(x, what)).map_or(-1, |(i, _)| i as i64)
    }
    #[op]
    pub fn rfind(a: ArrayArg, what: &Value, #[default(-1)] from: i64) -> i64 {
        let xs = items(&a.0);
        let from = norm(from, xs.len());
        if from < 0 {
            return -1;
        }
        (0..=(from as usize).min(xs.len().saturating_sub(1))).rev().find(|&i| ops::variant_eq(&xs[i], what)).map_or(-1, |i| i as i64)
    }
    #[op]
    pub fn count(a: ArrayArg, value: &Value) -> i64 {
        items(&a.0).iter().filter(|x| ops::variant_eq(x, value)).count() as i64
    }
    #[op]
    pub fn front(rt: &mut GdCtx, a: ArrayArg) -> Value {
        match items(&a.0).first() {
            Some(v) => v.clone(),
            None => {
                rt.engine_error("Can't take value from empty array.", None);
                Value::Nil
            }
        }
    }
    #[op]
    pub fn back(rt: &mut GdCtx, a: ArrayArg) -> Value {
        match items(&a.0).last() {
            Some(v) => v.clone(),
            None => {
                rt.engine_error("Can't take value from empty array.", None);
                Value::Nil
            }
        }
    }
    #[op]
    pub fn get(rt: &mut GdCtx, a: ArrayArg, index: i64) -> Value {
        let xs = items(&a.0);
        let i = norm(index, xs.len());
        if i < 0 || i as usize >= xs.len() {
            rt.engine_error(&format!("Index p_index = {index} is out of bounds (p_instance->size() = {}).", xs.len()), None);
            return Value::Nil;
        }
        xs[i as usize].clone()
    }
    #[op]
    pub fn set(rt: &mut GdCtx, a: ArrayArg, index: i64, value: Value) -> R<()> {
        check_writable(&a.0)?;
        let n = ops::with_array(&a.0, |x| x.items.len());
        let i = norm(index, n);
        if i < 0 || i as usize >= n {
            rt.engine_error(&format!("Index p_index = {index} is out of bounds (p_instance->size() = {n})."), None);
            return Ok(());
        }
        let v = match elem(&a.0) {
            Some(t) => typed_value(rt, value, &t)?,
            None => value,
        };
        ops::with_array_mut(&a.0, |x| x.items[i as usize] = v);
        Ok(())
    }
    #[op]
    pub fn resize(a: ArrayArg, size: i64) -> R<i64> {
        check_writable(&a.0)?;
        let fill = match elem(&a.0) {
            Some(t) => crate::types::default_value(&t),
            None => Value::Nil,
        };
        ops::with_array_mut(&a.0, |x| x.items.resize(size.max(0) as usize, fill));
        Ok(0)
    }
    #[op]
    pub fn fill(a: ArrayArg, value: Value) -> R<()> {
        check_writable(&a.0)?;
        ops::with_array_mut(&a.0, |x| x.items.iter_mut().for_each(|s| *s = value.clone()));
        Ok(())
    }
    #[op]
    pub fn duplicate(a: ArrayArg, #[default(false)] deep: bool) -> Value {
        let (xs, e) = ops::with_array(&a.0, |x| (x.items.clone(), x.elem.clone()));
        if deep {
            ops::new_array(xs.iter().map(deep_copy).collect(), e)
        } else {
            ops::new_array(xs, e)
        }
    }
    #[op]
    pub fn duplicate_deep(a: ArrayArg) -> Value {
        duplicate(a, true)
    }
    #[op]
    pub fn slice(a: ArrayArg, begin: i64, #[default(i32::MAX as i64)] end: i64, #[default(1)] step: i64, #[default(false)] deep: bool) -> Value {
        let (xs, e) = ops::with_array(&a.0, |x| (x.items.clone(), x.elem.clone()));
        let n = xs.len() as i64;
        let clampi = |i: i64| -> i64 {
            let i = if i < 0 { i + n } else { i };
            i.clamp(0, n)
        };
        let (b, en) = (clampi(begin), clampi(end));
        let mut out = Vec::new();
        if step > 0 {
            let mut i = b;
            while i < en {
                out.push(if deep { deep_copy(&xs[i as usize]) } else { xs[i as usize].clone() });
                i += step;
            }
        } else if step < 0 {
            let b = if begin < 0 { begin + n } else { begin.min(n - 1) };
            let en = if end < 0 { end + n } else { end };
            let mut i = b;
            while i > en && i >= 0 {
                out.push(xs[i as usize].clone());
                i += step;
            }
        }
        ops::new_array(out, e)
    }
    #[op]
    pub fn reverse(a: ArrayArg) -> R<()> {
        check_writable(&a.0)?;
        ops::with_array_mut(&a.0, |x| x.items.reverse());
        Ok(())
    }
    #[op]
    pub fn sort(rt: &mut GdCtx, a: ArrayArg) -> R<()> {
        check_writable(&a.0)?;
        let mut xs = items(&a.0);
        sort_values(rt, &mut xs);
        ops::with_array_mut(&a.0, |x| x.items = xs);
        Ok(())
    }
    #[op]
    pub fn sort_custom(rt: &mut GdCtx, a: ArrayArg, func: CallableArg) -> R<()> {
        check_writable(&a.0)?;
        let mut xs = items(&a.0);
        // Insertion sort: the comparator may run script code and fail.
        for i in 1..xs.len() {
            let mut j = i;
            while j > 0 {
                let lt = rt.call_callable(&func.0, &[xs[j].clone(), xs[j - 1].clone()])?;
                if ops::truthy(&lt) {
                    xs.swap(j, j - 1);
                    j -= 1;
                } else {
                    break;
                }
            }
        }
        ops::with_array_mut(&a.0, |x| x.items = xs);
        Ok(())
    }
    #[op]
    pub fn shuffle(rt: &mut GdCtx, a: ArrayArg) -> R<()> {
        check_writable(&a.0)?;
        let mut xs = items(&a.0);
        for i in (1..xs.len()).rev() {
            let j = (crate::builtins::utility::gd_utility::randi(rt) as usize) % (i + 1);
            xs.swap(i, j);
        }
        ops::with_array_mut(&a.0, |x| x.items = xs);
        Ok(())
    }
    #[op]
    pub fn pick_random(rt: &mut GdCtx, a: ArrayArg) -> Value {
        let xs = items(&a.0);
        if xs.is_empty() {
            return Value::Nil;
        }
        let i = (crate::builtins::utility::gd_utility::randi(rt) as usize) % xs.len();
        xs[i].clone()
    }
    #[op]
    pub fn max(rt: &mut GdCtx, a: ArrayArg) -> R<Value> {
        let xs = items(&a.0);
        let mut best: Option<Value> = None;
        for x in xs {
            best = Some(match best {
                None => x,
                Some(b) => {
                    if ops::truthy(&ops::binop(rt, ops::Op::Gt, &x, &b)?) {
                        x
                    } else {
                        b
                    }
                }
            });
        }
        Ok(best.unwrap_or_default())
    }
    #[op]
    pub fn min(rt: &mut GdCtx, a: ArrayArg) -> R<Value> {
        let xs = items(&a.0);
        let mut best: Option<Value> = None;
        for x in xs {
            best = Some(match best {
                None => x,
                Some(b) => {
                    if ops::truthy(&ops::binop(rt, ops::Op::Lt, &x, &b)?) {
                        x
                    } else {
                        b
                    }
                }
            });
        }
        Ok(best.unwrap_or_default())
    }
    #[op]
    pub fn map(rt: &mut GdCtx, a: ArrayArg, method: CallableArg) -> R<Value> {
        let xs = items(&a.0);
        let mut out = Vec::with_capacity(xs.len());
        for x in xs {
            out.push(rt.call_callable(&method.0, &[x])?);
        }
        Ok(ops::new_array(out, None))
    }
    #[op]
    pub fn filter(rt: &mut GdCtx, a: ArrayArg, method: CallableArg) -> R<Value> {
        let (xs, e) = ops::with_array(&a.0, |x| (x.items.clone(), x.elem.clone()));
        let mut out = Vec::new();
        for x in xs {
            if ops::truthy(&rt.call_callable(&method.0, std::slice::from_ref(&x))?) {
                out.push(x);
            }
        }
        Ok(ops::new_array(out, e))
    }
    #[op]
    pub fn reduce(rt: &mut GdCtx, a: ArrayArg, method: CallableArg, #[default(Value::Nil)] accum: Value) -> R<Value> {
        let xs = items(&a.0);
        let mut it = xs.into_iter();
        let mut acc = if accum.is_nil() { it.next().unwrap_or_default() } else { accum };
        for x in it {
            acc = rt.call_callable(&method.0, &[acc, x])?;
        }
        Ok(acc)
    }
    #[op]
    pub fn any(rt: &mut GdCtx, a: ArrayArg, method: CallableArg) -> R<bool> {
        for x in items(&a.0) {
            if ops::truthy(&rt.call_callable(&method.0, &[x])?) {
                return Ok(true);
            }
        }
        Ok(false)
    }
    #[op]
    pub fn all(rt: &mut GdCtx, a: ArrayArg, method: CallableArg) -> R<bool> {
        for x in items(&a.0) {
            if !ops::truthy(&rt.call_callable(&method.0, &[x])?) {
                return Ok(false);
            }
        }
        Ok(true)
    }
    #[op]
    pub fn bsearch(rt: &mut GdCtx, a: ArrayArg, value: &Value, #[default(true)] before: bool) -> R<i64> {
        let xs = items(&a.0);
        let (mut lo, mut hi) = (0usize, xs.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            let go_right = if before {
                ops::truthy(&ops::binop(rt, ops::Op::Lt, &xs[mid], value)?)
            } else {
                !ops::truthy(&ops::binop(rt, ops::Op::Lt, value, &xs[mid])?)
            };
            if go_right {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        Ok(lo as i64)
    }
    #[op]
    pub fn hash(a: ArrayArg) -> i64 {
        (ops::key_hash(&Value::Array(a.0.clone())) & 0xffff_ffff) as i64
    }
    #[op]
    pub fn is_read_only(a: ArrayArg) -> bool {
        ops::with_array(&a.0, |x| x.read_only)
    }
    #[op]
    pub fn make_read_only(a: ArrayArg) {
        ops::with_array_mut(&a.0, |x| x.read_only = true);
    }
    #[op]
    pub fn is_typed(a: ArrayArg) -> bool {
        elem(&a.0).is_some()
    }
    #[op]
    pub fn is_same_typed(a: ArrayArg, array: ArrayArg) -> bool {
        elem(&a.0) == elem(&array.0)
    }
    #[op]
    pub fn get_typed_builtin(a: ArrayArg) -> i64 {
        match elem(&a.0).as_deref() {
            None => vt::NIL,
            Some(t) => t.builtin_id().unwrap_or(vt::NIL),
        }
    }
    #[op]
    pub fn get_typed_class_name(a: ArrayArg) -> Value {
        typed_class_name(elem(&a.0).as_deref())
    }
    #[op]
    pub fn get_typed_script(a: ArrayArg) -> Value {
        typed_script(elem(&a.0).as_deref())
    }
}

/// The native class name of an element type: empty for no object type.
pub(crate) fn typed_class_name(t: Option<&TypeSpec>) -> Value {
    match t {
        Some(TypeSpec::Object(c)) => {
            // SAFETY: classes are immutable once built.
            let k = unsafe { crate::class::class_ref(c) };
            Value::name(&k.native)
        }
        _ => Value::name(""),
    }
}

/// The script class of an element type, or null.
pub(crate) fn typed_script(t: Option<&TypeSpec>) -> Value {
    match t {
        // SAFETY: classes are immutable once built.
        Some(TypeSpec::Object(c)) if unsafe { crate::class::class_ref(c) }.is_script => Value::Class(c.clone()),
        _ => Value::Nil,
    }
}

