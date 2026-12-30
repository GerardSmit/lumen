//! `string.templatelib.Template` and `Interpolation` (PEP 750), the values of t-string literals.

use crate::bind::{type_object, KwArgs, Py, This};
use crate::object::*;
use crate::vm::*;

/// Interpolation object
#[lumen_bind::class(name = "Interpolation", module = "string.templatelib", hint(py(final)))]
pub struct Interpolation {
    value: Value,
    expression: Value,
    conversion: Value,
    format_spec: Value,
}

/// Template object
#[lumen_bind::class(name = "Template", module = "string.templatelib", hint(py(final)))]
pub struct Template {
    strings: Value,
    interpolations: Value,
}

#[lumen_bind::class(name = "TemplateIter", module = "string.templatelib", hint(py(final)))]
pub struct TemplateIter {
    strings: Vec<Value>,
    interpolations: Vec<Value>,
    pos: usize,
}

pub(crate) fn interpolation_type(it: &mut Interp) -> Obj {
    let t = type_object::<Interpolation>(it);
    if let Some(d) = t.dict.borrow().as_ref() {
        if dict_get_str(d, "__match_args__").is_none() {
            let names = ["value", "expression", "conversion", "format_spec"];
            let names = names.iter().map(|n| Value::str(n)).collect();
            dict_set_str(d, "__match_args__", Value::tuple(names));
        }
    }
    t
}

fn new_interpolation(it: &mut Interp, data: Interpolation) -> Value {
    interpolation_type(it);
    Py::new(it, data).into_value()
}

fn check_conversion(it: &mut Interp, conversion: &Value) -> R<()> {
    if conversion.is_none() {
        return Ok(());
    }
    let Some(s) = conversion.as_str() else {
        let t = it.tp_name_of(conversion);
        return Err(it.type_error(&format!(
            "Interpolation() argument 'conversion' must be str, not {t}"
        )));
    };
    if !matches!(s, "a" | "r" | "s") {
        return Err(it.new_exc_str(
            "ValueError",
            "Interpolation() argument 'conversion' must be one of 's', 'a' or 'r'",
        ));
    }
    Ok(())
}

fn str_arg(it: &mut Interp, name: &str, v: &Value) -> R<()> {
    if v.as_str().is_some() {
        return Ok(());
    }
    let t = it.tp_name_of(v);
    Err(it.type_error(&format!(
        "Interpolation() argument '{name}' must be str, not {t}"
    )))
}

fn template_parts(v: &Value) -> Option<(Vec<Value>, Vec<Value>)> {
    let Value::Obj(o) = v else { return None };
    let Kind::Opaque(cell) = &o.kind else { return None };
    let b = cell.try_borrow().ok()?;
    let t = lumen_bind::class_view::<Template>(&**b)?;
    Some((
        t.strings.tuple_items()?.to_vec(),
        t.interpolations.tuple_items()?.to_vec(),
    ))
}

/// A template from its parts in order: adjacent strings join, and an empty string separates
/// adjacent interpolations and pads either end.
fn build(it: &mut Interp, args: &[Value]) -> R<Value> {
    let mut strings = Vec::new();
    let mut interpolations = Vec::new();
    let mut cur: Option<String> = None;
    for a in args {
        if let Some(s) = a.as_exact_str() {
            cur.get_or_insert_with(String::new).push_str(s);
        } else if Py::<Interpolation>::from_value(it, a).is_some() {
            strings.push(Value::string(cur.take().unwrap_or_default()));
            interpolations.push(a.clone());
        } else {
            let t = it.tp_name_of(a);
            return Err(it.type_error(&format!(
                "Template.__new__ *args need to be of type 'str' or 'Interpolation', got {t}"
            )));
        }
    }
    strings.push(Value::string(cur.unwrap_or_default()));
    Ok(make_template(it, strings, interpolations))
}

fn make_template(it: &mut Interp, strings: Vec<Value>, interpolations: Vec<Value>) -> Value {
    Py::new(
        it,
        Template {
            strings: Value::tuple(strings),
            interpolations: Value::tuple(interpolations),
        },
    )
    .into_value()
}

#[lumen_bind::methods]
impl Interpolation {
    #[constructor(hint(py(text_signature = "(value, expression='', conversion=None, format_spec='')")))]
    fn new(
        _cls: This<Value>,
        it: &mut Interp,
        #[kw] value: &Value,
        #[kw] expression: Option<&Value>,
        #[kw] conversion: Option<&Value>,
        #[kw] format_spec: Option<&Value>,
    ) -> R<Value> {
        let expression = expression.cloned().unwrap_or_else(|| Value::str(""));
        str_arg(it, "expression", &expression)?;
        let conversion = conversion.cloned().unwrap_or(Value::None);
        check_conversion(it, &conversion)?;
        let format_spec = format_spec.cloned().unwrap_or_else(|| Value::str(""));
        str_arg(it, "format_spec", &format_spec)?;
        Ok(new_interpolation(
            it,
            Interpolation {
                value: value.clone(),
                expression,
                conversion,
                format_spec,
            },
        ))
    }

    #[getter]
    fn value(&self) -> Value {
        self.value.clone()
    }

    #[getter]
    fn expression(&self) -> Value {
        self.expression.clone()
    }

    #[getter]
    fn conversion(&self) -> Value {
        self.conversion.clone()
    }

    #[getter]
    fn format_spec(&self) -> Value {
        self.format_spec.clone()
    }

    #[proto(repr)]
    fn repr(slf: This<Py<Self>>, it: &mut Interp) -> R<String> {
        let parts = {
            let d = slf.0.borrow(it)?;
            [d.value.clone(), d.expression.clone(), d.conversion.clone(), d.format_spec.clone()]
        };
        let name = it.type_name_of(slf.0.value());
        let mut reprs = Vec::with_capacity(4);
        for p in &parts {
            reprs.push(it.repr_of(p)?);
        }
        Ok(format!("{name}({})", reprs.join(", ")))
    }

    #[method(name = "__reduce__", hint(py(text_signature = "")))]
    fn reduce(slf: This<Py<Self>>, it: &mut Interp) -> R<Value> {
        let d = slf.0.borrow(it)?;
        let args = vec![d.value.clone(), d.expression.clone(), d.conversion.clone(), d.format_spec.clone()];
        drop(d);
        let cls = it.type_of(slf.0.value());
        Ok(Value::tuple(vec![Value::Obj(cls), Value::tuple(args)]))
    }

    #[classmethod(name = "__class_getitem__", hint(py(text_signature = "")))]
    fn class_getitem(cls: This<Value>, it: &mut Interp, item: &Value) -> Value {
        it.make_alias(cls.0, item)
    }
}

#[lumen_bind::methods]
impl Template {
    #[constructor(hint(py(text_signature = "(*args)")))]
    fn new(
        _cls: This<Value>,
        it: &mut Interp,
        #[varargs] args: &[Value],
        #[varkw] kwargs: KwArgs,
    ) -> R<Value> {
        if !kwargs.is_empty() {
            return Err(it.type_error("Template.__new__ only accepts *args arguments"));
        }
        build(it, args)
    }

    #[getter]
    fn strings(&self) -> Value {
        self.strings.clone()
    }

    #[getter]
    fn interpolations(&self) -> Value {
        self.interpolations.clone()
    }

    #[getter]
    fn values(slf: This<Py<Self>>, it: &mut Interp) -> R<Value> {
        let items = slf.0.borrow(it)?.interpolations.tuple_items().unwrap_or(&[]).to_vec();
        let mut out = Vec::with_capacity(items.len());
        for i in &items {
            let v = Py::<Interpolation>::from_value(it, i)
                .map(|p| p.borrow(it).map(|d| d.value.clone()))
                .transpose()?
                .unwrap_or(Value::None);
            out.push(v);
        }
        Ok(Value::tuple(out))
    }

    #[proto(iter)]
    fn iter(&self, it: &mut Interp) -> Value {
        let iter = TemplateIter {
            strings: self.strings.tuple_items().unwrap_or(&[]).to_vec(),
            interpolations: self.interpolations.tuple_items().unwrap_or(&[]).to_vec(),
            pos: 0,
        };
        Py::new(it, iter).into_value()
    }

    #[proto(add)]
    fn add(slf: This<Py<Self>>, it: &mut Interp, other: &Value) -> R<Value> {
        let Some((s2, i2)) = template_parts(other) else {
            return Ok(Value::NotImplemented);
        };
        let (mut s1, mut i1) = template_parts(slf.0.value()).expect("a template");
        let last = s1.pop().unwrap_or_else(|| Value::str(""));
        let mut joined = last.as_str().unwrap_or("").to_string();
        joined.push_str(s2.first().and_then(|s| s.as_str()).unwrap_or(""));
        s1.push(Value::string(joined));
        s1.extend(s2.into_iter().skip(1));
        i1.extend(i2);
        Ok(make_template(it, s1, i1))
    }

    #[proto(repr)]
    fn repr(slf: This<Py<Self>>, it: &mut Interp) -> R<String> {
        let (s, i) = {
            let d = slf.0.borrow(it)?;
            (d.strings.clone(), d.interpolations.clone())
        };
        let name = it.type_name_of(slf.0.value());
        let s = it.repr_of(&s)?;
        let i = it.repr_of(&i)?;
        Ok(format!("{name}(strings={s}, interpolations={i})"))
    }

    #[method(name = "__reduce__", hint(py(text_signature = "")))]
    fn reduce(slf: This<Py<Self>>, it: &mut Interp) -> R<Value> {
        let (s, i) = {
            let d = slf.0.borrow(it)?;
            (d.strings.clone(), d.interpolations.clone())
        };
        let m = it.import_module("string.templatelib")?;
        let f = it.get_attr_str(&Value::Obj(m), "_template_unpickle")?;
        Ok(Value::tuple(vec![f, Value::tuple(vec![s, i])]))
    }

    #[classmethod(name = "__class_getitem__", hint(py(text_signature = "")))]
    fn class_getitem(cls: This<Value>, it: &mut Interp, item: &Value) -> Value {
        it.make_alias(cls.0, item)
    }
}

#[lumen_bind::methods]
impl TemplateIter {
    #[proto(iter)]
    fn iter(slf: This<Value>) -> Value {
        slf.0
    }

    #[proto(next)]
    fn next(&mut self) -> Option<Value> {
        loop {
            let k = self.pos / 2;
            let v = if self.pos % 2 == 0 {
                let s = self.strings.get(k)?.clone();
                self.pos += 1;
                if s.as_str().is_some_and(str::is_empty) {
                    continue;
                }
                s
            } else {
                let i = self.interpolations.get(k)?.clone();
                self.pos += 1;
                i
            };
            return Some(v);
        }
    }
}

/// `BUILD_INTERPOLATION`: `(value, expression, conversion, format_spec)` from a t-string field.
pub fn build_interpolation(it: &mut Interp, parts: Value) -> R<Value> {
    let p = parts.tuple_items().unwrap_or(&[]);
    let [value, expression, conversion, format_spec] = p else {
        return Err(it.new_exc_str("SystemError", "bad interpolation operand"));
    };
    let data = Interpolation {
        value: value.clone(),
        expression: expression.clone(),
        conversion: conversion.clone(),
        format_spec: format_spec.clone(),
    };
    Ok(new_interpolation(it, data))
}

/// `BUILD_TEMPLATE`: a t-string literal from its strings and interpolations tuples.
pub fn build_template(it: &mut Interp, strings: Value, interpolations: Value) -> Value {
    Py::new(it, Template { strings, interpolations }).into_value()
}
