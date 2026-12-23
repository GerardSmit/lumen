//! The methods of strings that take patterns, but for `replace` and `replaceAll`.

use super::replace::{asked, in_units};
use super::steps::most_pieces;
use super::usual::usual;
use super::*;

fn require_string(i: &Interp, this: &Value, name: &str) -> Result<(), Value> {
    if matches!(this, Value::Undefined | Value::Null) {
        return Err(i.make_error("TypeError", format!("String.prototype.{name} called on null or undefined")));
    }
    Ok(())
}

/// What the method of the well-known symbol `name` of a RegExp for `source`, which is no RegExp, makes of `this`.
fn by_pattern(i: &mut Interp, source: &Value, flags: &str, name: &str, this: &Value) -> Result<Value, Value> {
    let s = this_string(i, this)?;
    let source = match source {
        Value::Undefined => crate::jstr::empty(),
        source => ab(i.to_string(source))?,
    };
    let re = ab(i.make_regexp(&source, flags))?;
    let key = well_known_key(i, name).expect("known in every realm");
    let method = ab(i.get_member(&re, &key))?;
    ab(i.call(method, re, &[Value::Str(s)]))
}

pub(crate) fn nf_string_match(i: &mut Interp, this: Value, a: &[Value]) -> Result<Value, Value> {
    require_string(i, &this, "match")?;
    let re = arg(a, 0);
    if usual(i, &re).is_some() {
        return re_sym_match(i, re, &[this]);
    }
    match asked(i, &re, "match", std::slice::from_ref(&this))? {
        Some(made) => Ok(made),
        None => by_pattern(i, &re, "", "match", &this),
    }
}

pub(crate) fn nf_string_search(i: &mut Interp, this: Value, a: &[Value]) -> Result<Value, Value> {
    require_string(i, &this, "search")?;
    let re = arg(a, 0);
    if usual(i, &re).is_some() {
        return re_sym_search(i, re, &[this]);
    }
    match asked(i, &re, "search", std::slice::from_ref(&this))? {
        Some(made) => Ok(made),
        None => by_pattern(i, &re, "", "search", &this),
    }
}

pub(crate) fn nf_string_match_all(i: &mut Interp, this: Value, a: &[Value]) -> Result<Value, Value> {
    require_string(i, &this, "matchAll")?;
    let re = arg(a, 0);
    if arg_is_regexp(i, &re)? {
        let flags = ab(i.get_member(&re, "flags"))?;
        if matches!(flags, Value::Undefined | Value::Null) {
            return Err(i.make_error("TypeError", "regexp.flags is null or undefined"));
        }
        if !ab(i.to_string(&flags))?.contains('g') {
            return Err(i.make_error("TypeError", "String.prototype.matchAll called with a non-global RegExp"));
        }
    }
    match asked(i, &re, "matchAll", std::slice::from_ref(&this))? {
        Some(made) => Ok(made),
        None => by_pattern(i, &re, "g", "matchAll", &this),
    }
}

pub(crate) fn nf_string_split(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    require_string(i, &this, "split")?;
    let (separator, limit) = (arg(args, 0), arg(args, 1));
    if usual(i, &separator).is_some() {
        return re_sym_split(i, separator, &[this, limit]);
    }
    if let Some(made) = asked(i, &separator, "split", &[this.clone(), limit.clone()])? {
        return Ok(made);
    }
    let s = this_string(i, &this)?;
    let limit = most_pieces(i, &limit)?;
    // The separator becomes a string even when nothing is split.
    let separator = match separator {
        Value::Undefined => None,
        separator => Some(ab(i.to_string(&separator))?),
    };
    if limit == 0 {
        return Ok(i.make_array(Vec::new()));
    }
    let Some(separator) = separator else { return Ok(i.make_array(vec![Value::Str(s)])) };
    if separator.is_empty() {
        let units = crate::jstr::units(&s);
        return Ok(i.make_array(units.into_iter().take(limit).map(|u| Value::Str(crate::jstr::unit_lstr(u))).collect()));
    }
    if !needle_bytewise(&separator) {
        let (units, wanted) = (crate::jstr::units(&s), crate::jstr::units(&separator));
        let ends = in_units(&units, &wanted).map(|at| (at, at + wanted.len())).chain([(units.len(), 0)]);
        let pieces = ends.scan(0, |from, (at, next)| Some(crate::jstr::from_units(&units[std::mem::replace(from, next)..at])));
        return Ok(i.make_array(pieces.take(limit).map(Value::from_string).collect()));
    }
    // One of many pieces makes them only when they are read.
    if let Some(view) = crate::split_view::split_offsets(&s, &separator, limit) {
        return Ok(crate::split_view::make_view(&i.array_proto, view));
    }
    Ok(i.make_array(s.split(separator.as_str()).take(limit).map(|piece| Value::Str(s.sub(piece))).collect()))
}

/// `split` of a string where no code of the program runs for it.
#[cfg(feature = "jit")]
pub(in crate::builtins) fn quick_split(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let (Value::Str(s), Some(separator)) = (this, args.first()) else { return None };
    let limit = args.get(1).unwrap_or(&Value::Undefined);
    match separator {
        Value::Obj(_) => super::usual::quick::split(i, s, separator, limit),
        _ if matches!(limit, Value::Obj(_)) => None,
        _ => nf_string_split(i, this.clone(), args).ok(),
    }
}
