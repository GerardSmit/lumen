//! `Dictionary` methods.

use crate::bind::DictArg;
use crate::ops::{self, err, R};
use crate::runtime::GdCtx;
use crate::value::{vt, Value};

fn writable(d: &DictArg) -> R<()> {
    if ops::with_dict(&d.0, |x| x.read_only) {
        return Err(err("Invalid call. Dictionary is read-only."));
    }
    Ok(())
}

#[lumen_bind::module(name = "Dictionary")]
pub mod dict_methods {
    use super::*;

    #[op]
    pub fn size(d: DictArg) -> i64 {
        ops::with_dict(&d.0, |x| x.map.len() as i64)
    }
    #[op]
    pub fn is_empty(d: DictArg) -> bool {
        ops::with_dict(&d.0, |x| x.map.is_empty())
    }
    #[op]
    pub fn has(d: DictArg, key: &Value) -> bool {
        ops::dict_get(&d.0, key).is_some()
    }
    #[op]
    pub fn has_all(d: DictArg, keys: &Value) -> bool {
        ops::array_items(keys).unwrap_or_default().iter().all(|k| ops::dict_get(&d.0, k).is_some())
    }
    #[op]
    pub fn get(d: DictArg, key: &Value, default: Option<Value>) -> Value {
        ops::dict_get(&d.0, key).or(default).unwrap_or_default()
    }
    #[op]
    pub fn get_or_add(d: DictArg, key: Value, default: Option<Value>) -> R<Value> {
        if let Some(v) = ops::dict_get(&d.0, &key) {
            return Ok(v);
        }
        writable(&d)?;
        let v = default.unwrap_or_default();
        ops::dict_set(&d.0, key, v.clone());
        Ok(v)
    }
    #[op]
    pub fn set(rt: &mut GdCtx, d: DictArg, key: Value, value: Value) -> R<bool> {
        crate::lang::set_index(rt, &Value::Dict(d.0.clone()), &key, value)?;
        Ok(true)
    }
    #[op]
    pub fn erase(d: DictArg, key: &Value) -> R<bool> {
        writable(&d)?;
        Ok(ops::dict_remove(&d.0, key))
    }
    #[op]
    pub fn clear(d: DictArg) -> R<()> {
        writable(&d)?;
        let keys: Vec<Value> = ops::dict_entries(&d.0).into_iter().map(|e| e.0).collect();
        for k in keys {
            ops::dict_remove(&d.0, &k);
        }
        Ok(())
    }
    #[op]
    pub fn keys(d: DictArg) -> Value {
        let k = ops::with_dict(&d.0, |x| x.key.clone());
        ops::new_array(ops::dict_entries(&d.0).into_iter().map(|e| e.0).collect(), k)
    }
    #[op]
    pub fn values(d: DictArg) -> Value {
        let v = ops::with_dict(&d.0, |x| x.val.clone());
        ops::new_array(ops::dict_entries(&d.0).into_iter().map(|e| e.1).collect(), v)
    }
    #[op]
    pub fn find_key(d: DictArg, value: &Value) -> Value {
        ops::dict_entries(&d.0).into_iter().find(|(_, v)| ops::variant_eq(v, value)).map(|e| e.0).unwrap_or_default()
    }
    #[op]
    pub fn duplicate(d: DictArg, #[default(false)] deep: bool) -> Value {
        if deep {
            return crate::builtins::array::deep_copy(&Value::Dict(d.0.clone()));
        }
        let (k, v) = ops::with_dict(&d.0, |x| (x.key.clone(), x.val.clone()));
        let out = ops::new_dict(k, v);
        let Value::Dict(og) = &out else { unreachable!() };
        for (a, b) in ops::dict_entries(&d.0) {
            ops::dict_set(og, a, b);
        }
        out
    }
    #[op]
    pub fn merge(d: DictArg, dictionary: DictArg, #[default(false)] overwrite: bool) -> R<()> {
        writable(&d)?;
        for (k, v) in ops::dict_entries(&dictionary.0) {
            if overwrite || ops::dict_get(&d.0, &k).is_none() {
                ops::dict_set(&d.0, k, v);
            }
        }
        Ok(())
    }
    #[op]
    pub fn merged(d: DictArg, dictionary: DictArg, #[default(false)] overwrite: bool) -> Value {
        let out = duplicate(DictArg(d.0.clone()), false);
        let Value::Dict(og) = &out else { unreachable!() };
        for (k, v) in ops::dict_entries(&dictionary.0) {
            if overwrite || ops::dict_get(og, &k).is_none() {
                ops::dict_set(og, k, v);
            }
        }
        out
    }
    #[op]
    pub fn hash(d: DictArg) -> i64 {
        (ops::key_hash(&Value::Dict(d.0.clone())) & 0xffff_ffff) as i64
    }
    #[op]
    pub fn is_read_only(d: DictArg) -> bool {
        ops::with_dict(&d.0, |x| x.read_only)
    }
    #[op]
    pub fn make_read_only(d: DictArg) {
        ops::with_dict_mut(&d.0, |x| x.read_only = true);
    }
    #[op]
    pub fn is_typed(d: DictArg) -> bool {
        ops::with_dict(&d.0, |x| x.key.is_some() || x.val.is_some())
    }
    #[op]
    pub fn is_typed_key(d: DictArg) -> bool {
        ops::with_dict(&d.0, |x| x.key.is_some())
    }
    #[op]
    pub fn is_typed_value(d: DictArg) -> bool {
        ops::with_dict(&d.0, |x| x.val.is_some())
    }
    #[op]
    pub fn get_typed_key_builtin(d: DictArg) -> i64 {
        ops::with_dict(&d.0, |x| x.key.as_deref().and_then(|t| t.builtin_id()).unwrap_or(vt::NIL))
    }
    #[op]
    pub fn get_typed_value_builtin(d: DictArg) -> i64 {
        ops::with_dict(&d.0, |x| x.val.as_deref().and_then(|t| t.builtin_id()).unwrap_or(vt::NIL))
    }
    #[op]
    pub fn get_typed_key_class_name(d: DictArg) -> Value {
        ops::with_dict(&d.0, |x| crate::builtins::array::typed_class_name(x.key.as_deref()))
    }
    #[op]
    pub fn get_typed_value_class_name(d: DictArg) -> Value {
        ops::with_dict(&d.0, |x| crate::builtins::array::typed_class_name(x.val.as_deref()))
    }
    #[op]
    pub fn get_typed_key_script(d: DictArg) -> Value {
        ops::with_dict(&d.0, |x| crate::builtins::array::typed_script(x.key.as_deref()))
    }
    #[op]
    pub fn get_typed_value_script(d: DictArg) -> Value {
        ops::with_dict(&d.0, |x| crate::builtins::array::typed_script(x.val.as_deref()))
    }
    #[op]
    pub fn is_same_typed(d: DictArg, dictionary: DictArg) -> bool {
        let a = ops::with_dict(&d.0, |x| (x.key.clone(), x.val.clone()));
        let b = ops::with_dict(&dictionary.0, |x| (x.key.clone(), x.val.clone()));
        a == b
    }
}

