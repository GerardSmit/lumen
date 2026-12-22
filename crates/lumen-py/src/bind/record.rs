//! Python records. The slow path is subscription for dicts and attribute access
//! for other objects. Numeric specialization never invokes a Python hook and
//! never retains a borrow while the ordinary conversion runs.

use super::{Interp, Obj, PyCx, PyHost, Value, R};
use crate::dict::{PyDict, Row};
use crate::object::{Kind, Object};
use lumen_bind::{Field, Kind as ValueKind, RecordHost, Slot};
use lumen_vm::table::record::{self, Hints, Number, Source, Templates};
use lumen_vm::table::RecordCache;
use std::cell::RefCell;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(crate) struct Records {
    pub hints: Hints,
    plans: RecordCache,
    outputs: Templates<Field, Row>,
}

impl Interp {
    /// Enable or disable numeric record specialization for this interpreter.
    /// Enabled by default. Disabling clears allocation feedback. Previously
    /// allocated objects remain valid and expand normally when necessary.
    pub fn set_record_specialization(&mut self, enabled: bool) {
        self.sh.ordinary_records = !enabled;
        if !enabled {
            self.sh.records = None;
        }
    }
}

impl Records {
    fn new() -> Box<Self> {
        #[cfg(feature = "jit")]
        crate::shared::note_records();
        Box::default()
    }

    fn read<const N: usize>(
        &self,
        data: &RefCell<PyDict>,
        names: &'static [Field],
        defaults: Option<[f64; N]>,
    ) -> Option<[f64; N]> {
        let mut d = data.try_borrow_mut().ok()?;
        let read = |row: &Row, packed| {
            self.plans.gather(
                Source {
                    shape: None,
                    len: row.len(),
                    packed,
                },
                names,
                |f| match f.snake.as_bytes() {
                    [b] => row.find_identity(record::byte_key(*b)),
                    _ => row.keys().position(|k| k.as_str_kind() == Some(f.snake)),
                },
                |i| Some(row.get(i)?.to_f64()),
                |_| defaults,
            )
        };
        if let Some(row) = d.row() {
            return Some(read(&row, true)?.values);
        }
        let row = d.candidate()?;
        let result = read(&row, false)?;
        if result.specialize {
            d.promote(&self.hints, row);
        }
        Some(result.values)
    }
}

/// Ordinary field lookup also reuses immutable key objects. Keep the
/// cache bounded and do not hold its borrow across user code.
#[derive(Default)]
struct Names([Option<(&'static str, Obj)>; 32]);

fn key(it: &mut Interp, name: &'static str) -> Obj {
    let shared = it.names.clone();
    let names = it.native_state::<Names>();
    let ptr = name.as_ptr() as usize;
    let entry = &mut names.0[(ptr ^ (ptr >> 6)) % 32];
    if let Some((old, key)) = entry {
        if *old == name {
            return key.clone();
        }
    }
    let key = shared.borrow_mut().get(name.as_bytes());
    *entry = Some((name, key.clone()));
    key
}

fn output_layout(names: &[Field], hints: &Hints) -> Option<Row> {
    let mut row = Row::default();
    for (i, f) in names.iter().enumerate() {
        if names[..i].iter().any(|old| old.snake == f.snake) {
            return None;
        }
        let Value::Obj(key) = Value::str(f.snake) else {
            return None;
        };
        let id = crate::dict::key_id(&key);
        row.push(key, id, Number::Float(0.))?;
    }
    crate::dict::train(hints, &row);
    Some(row)
}

impl RecordHost for PyHost {
    fn kind(cx: &PyCx<'_>, v: &Value) -> ValueKind {
        match v {
            Value::None => ValueKind::None,
            Value::Bool(_) => ValueKind::Bool,
            Value::Int(_) | Value::Float(_) => ValueKind::Number,
            Value::Obj(o) => match &o.kind {
                Kind::Dict(_) | Kind::Instance => ValueKind::Record,
                Kind::Str(_) => ValueKind::Str,
                Kind::List(_) | Kind::Tuple(_) => ValueKind::List,
                Kind::Int(_) => ValueKind::BigInt,
                Kind::Float(_) => ValueKind::Number,
                _ if cx.it().is_buffer(v) => ValueKind::Bytes,
                _ => ValueKind::Other,
            },
            _ => ValueKind::Other,
        }
    }

    fn field(cx: &PyCx<'_>, v: &Value, name: Field, _: Slot) -> R<Option<Value>> {
        let it = cx.it();
        let k = key(it, name.snake);
        if let Value::Obj(o) = v {
            if matches!(o.kind, Kind::Dict(_)) {
                let key = Value::Obj(k);
                if o.cls.is_none() {
                    return it.dict_get(o, &key);
                }
                return match it.getitem(v, &key) {
                    Err(e) if it.exc_is(&e, "KeyError") => Ok(None),
                    r => r.map(Some),
                };
            }
        }
        match it.get_attr(v, &k) {
            Err(e) if it.exc_is(&e, "AttributeError") => Ok(None),
            r => r.map(Some),
        }
    }

    fn record(it: &mut Interp, names: &[Field], values: &[Value]) -> R<Value> {
        let d = it.new_dict();
        for (f, v) in names.iter().zip(values) {
            crate::vm::dict_set_name(&d, &key(it, f.snake), v.clone());
        }
        Ok(Value::Obj(d))
    }

    #[inline]
    fn try_read_floats<const N: usize>(
        cx: &PyCx<'_>,
        v: &Value,
        names: &'static [Field],
        defaults: Option<[f64; N]>,
    ) -> Option<[f64; N]> {
        let Value::Obj(o) = v else { return None };
        let it = cx.it();
        if it.sh.ordinary_records {
            return None;
        }
        let dict;
        let data = match &o.kind {
            Kind::Dict(d) if o.cls.is_none() => d,
            Kind::Instance => {
                let cls = o.cls.as_ref()?;
                // As in attr_ic: a class member, descriptor or user hook must
                // run through attribute lookup, including after class mutation.
                if it.hooks_of(cls) != 0
                    || names
                        .iter()
                        .any(|f| f.snake.starts_with("__") || it.lookup_mro(cls, f.snake).is_some())
                {
                    return None;
                }
                dict = o.dict.try_borrow().ok()?;
                let d = dict.as_ref()?;
                if d.cls.is_some() {
                    return None;
                }
                let Kind::Dict(data) = &d.kind else {
                    return None;
                };
                data
            }
            _ => return None,
        };
        it.sh
            .records
            .get_or_insert_with(Records::new)
            .read(data, names, defaults)
    }

    #[inline]
    fn try_write_floats<const N: usize>(
        it: &mut Interp,
        names: &'static [Field],
        values: [f64; N],
    ) -> Option<Value> {
        if it.sh.ordinary_records || names.len() != N || !record::inline_width(N) {
            return None;
        }
        let records = it.sh.records.get_or_insert_with(Records::new);
        let layout = records
            .outputs
            .get_or_prepare(names, || output_layout(names, &records.hints))?;
        let row = layout.with_floats(values)?;
        Some(Value::Obj(Object::new(Kind::Dict(RefCell::new(
            PyDict::packed(row),
        )))))
    }
}
