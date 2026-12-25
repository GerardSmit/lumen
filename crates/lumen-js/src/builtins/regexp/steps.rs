//! The methods of RegExps step by step as the language has them, for those of which a program can tell what is read and
//! called: with a method, a getter or a `lastIndex` of its own, or of a class of its own.

use super::replace::{parts, Joined, Part};
use super::usual::{bare, given, match_object, usual};
use super::*;
use crate::lstr::LStr;
use crate::regex::{Runner, Text};

/// `RegExp.prototype.exec`
pub(crate) fn regexp_exec(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    if pattern_of(&this).is_none() {
        return Err(i.make_error("TypeError", "exec on non-RegExp"));
    }
    let s = ab(i.to_string(&arg(args, 0)))?;
    if let Some(re) = bare(i, &this) {
        let made = re.exec(i, &s);
        return given(i, made);
    }
    // `lastIndex` is read whether or not it matters. That may change the pattern.
    let last = ab(i.get_member(&this, "lastIndex"))?;
    let last = to_length_val(i, &last)?;
    let Some(re) = pattern_of(&this) else { return Err(i.make_error("TypeError", "exec on non-RegExp")) };
    let (text, moves) = (i.re_texts.text(&s, re.unicode), re.global || re.sticky);
    let mut run = Runner::default();
    let found = match if moves { last } else { 0 } {
        from if from > text.unit_of(text.len()) as u64 => None,
        from => text.exec(&mut run, &re, &re.from(text.element_of(from as usize))).map_err(|e| backtrack_error(i, e))?,
    };
    if moves {
        let last = found.map_or(0, |m| text.unit_of(m.whole().1));
        set_throw(i, &this, "lastIndex", Value::Num(last as f64))?;
    }
    let Some(m) = found else { return Ok(Value::Null) };
    i.note_match(&re, &s, m.whole().0);
    Ok(Value::Obj(match_object(i, &re, &text, &s, &m)))
}

/// RegExpExec: what `exec` of `r` gives for `s`, an object or null.
pub(in crate::builtins) fn exec_on(i: &mut Interp, r: &Value, s: &LStr) -> Result<Value, Value> {
    if let Some(re) = usual(i, r) {
        let made = re.exec(i, s);
        return given(i, made);
    }
    let exec = ab(i.get_member(r, "exec"))?;
    if !exec.is_callable() {
        return regexp_exec(i, r.clone(), &[Value::Str(s.clone())]);
    }
    let found = ab(i.call(exec, r.clone(), &[Value::Str(s.clone())]))?;
    if !matches!(found, Value::Obj(_) | Value::Null) {
        return Err(i.make_error("TypeError", "RegExp exec method returned something other than an Object or null"));
    }
    Ok(found)
}

/// `RegExp.prototype.test`
pub(in crate::builtins) fn re_test(i: &mut Interp, this: Value, a: &[Value]) -> Result<Value, Value> {
    require_regexp_this(i, &this, "RegExp.prototype.test")?;
    let s = ab(i.to_string(&arg(a, 0)))?;
    if let Some(re) = usual(i, &this) {
        let found = re.test(i, &s);
        return given(i, found).map(Value::Bool);
    }
    Ok(Value::Bool(!matches!(exec_on(i, &this, &s)?, Value::Null)))
}

/// The methods for `String.prototype.match` and the like read flags and call `exec` as they would of any object.
fn require_regexp_this(i: &Interp, this: &Value, name: &str) -> Result<(), Value> {
    match this {
        Value::Obj(_) => Ok(()),
        _ => Err(i.make_error("TypeError", format!("{name} called on a non-object"))),
    }
}

fn flags_of(i: &mut Interp, this: &Value) -> Result<LStr, Value> {
    let flags = ab(i.get_member(this, "flags"))?;
    ab(i.to_string(&flags))
}

fn whole_characters(flags: &str) -> bool {
    flags.contains(['u', 'v'])
}

/// The text that `found`, given by an `exec`, has for the match. After an empty one `this` goes on with the next
/// element.
fn matched(i: &mut Interp, this: &Value, found: &Value, s: &LStr, whole: bool) -> Result<LStr, Value> {
    let text = ab(i.get_member(found, "0"))?;
    let text = ab(i.to_string(&text))?;
    if text.is_empty() {
        let last = ab(i.get_member(this, "lastIndex"))?;
        let last = to_length_val(i, &last)?;
        set_throw(i, this, "lastIndex", Value::Num(advance_string_index(last, s, whole) as f64))?;
    }
    Ok(text)
}

pub(super) fn re_sym_match(i: &mut Interp, this: Value, a: &[Value]) -> Result<Value, Value> {
    require_regexp_this(i, &this, "[Symbol.match]")?;
    let s = ab(i.to_string(&arg(a, 0)))?;
    if let Some(re) = usual(i, &this) {
        let made = re.match_in(i, &s);
        return given(i, made);
    }
    let flags = flags_of(i, &this)?;
    if !flags.contains('g') {
        return exec_on(i, &this, &s);
    }
    set_throw(i, &this, "lastIndex", Value::Num(0.0))?;
    let mut all = Vec::new();
    loop {
        let found = exec_on(i, &this, &s)?;
        if matches!(found, Value::Null) {
            break;
        }
        all.push(Value::Str(matched(i, &this, &found, &s, whole_characters(&flags))?));
    }
    Ok(if all.is_empty() { Value::Null } else { i.make_array(all) })
}

pub(super) fn re_sym_search(i: &mut Interp, this: Value, a: &[Value]) -> Result<Value, Value> {
    require_regexp_this(i, &this, "[Symbol.search]")?;
    let s = ab(i.to_string(&arg(a, 0)))?;
    if let Some(re) = usual(i, &this) {
        let made = re.search(i, &s);
        return given(i, made);
    }
    let before = ab(i.get_member(&this, "lastIndex"))?;
    if !same_value(&before, &Value::Num(0.0)) {
        set_throw(i, &this, "lastIndex", Value::Num(0.0))?;
    }
    let found = exec_on(i, &this, &s)?;
    let now = ab(i.get_member(&this, "lastIndex"))?;
    if !same_value(&now, &before) {
        set_throw(i, &this, "lastIndex", before)?;
    }
    match found {
        Value::Null => Ok(Value::Num(-1.0)),
        found => ab(i.get_member(&found, "index")),
    }
}

pub(in crate::builtins) fn re_sym_replace(i: &mut Interp, this: Value, a: &[Value]) -> Result<Value, Value> {
    require_regexp_this(i, &this, "[Symbol.replace]")?;
    let s = ab(i.to_string(&arg(a, 0)))?;
    let with = arg(a, 1);
    let calls = with.is_callable();
    let with_text = if calls { crate::jstr::empty() } else { ab(i.to_string(&with))? };
    if let Some(re) = usual(i, &this) {
        if calls {
            return re.replace_with(i, &s, &with);
        }
        let made = re.replace(i, &s, &with_text);
        return given(i, made);
    }
    let flags = flags_of(i, &this)?;
    let global = flags.contains('g');
    if global {
        set_throw(i, &this, "lastIndex", Value::Num(0.0))?;
    }
    let mut all = Vec::new();
    loop {
        let found = exec_on(i, &this, &s)?;
        if matches!(found, Value::Null) {
            break;
        }
        all.push(found.clone());
        if !global {
            break;
        }
        matched(i, &this, &found, &s, whole_characters(&flags))?;
    }
    let text = i.re_texts.text(&s, false);
    let (mut out, mut from) = (Joined::with_room(s.len()), 0);
    for found in &all {
        let found = Found::of(i, found, text.len())?;
        let with = if calls {
            let given = found.call(i, &with, &s)?;
            ab(i.to_string(&given))?
        } else {
            found.expand(i, &text, &with_text)?
        };
        if found.at >= from {
            out.push(&text.piece(from, found.at));
            out.push(&with);
            from = found.at + crate::jstr::unit_len(&found.text);
        }
    }
    if from < text.len() {
        out.push(&text.piece(from, text.len()));
    }
    out.finish(i)
}

/// What an `exec` gave, as `replace` reads it.
struct Found {
    text: LStr,
    /// The unit that it begins with.
    at: usize,
    /// The groups from the first one on, texts or undefined.
    groups: Vec<Value>,
    names: Value,
}

impl Found {
    fn of(i: &mut Interp, found: &Value, len: usize) -> Result<Found, Value> {
        let n = ab(i.get_member(found, "length"))?;
        let n = to_length_val(i, &n)?;
        let text = ab(i.get_member(found, "0"))?;
        let text = ab(i.to_string(&text))?;
        let at = ab(i.get_member(found, "index"))?;
        // The cast takes NaN and all below zero to zero.
        let at = (ab(i.to_number(&at))? as usize).min(len);
        let mut groups = Vec::new();
        for g in 1..n {
            groups.push(match ab(i.get_member(found, &g.to_string()))? {
                Value::Undefined => Value::Undefined,
                group => Value::Str(ab(i.to_string(&group))?),
            });
        }
        let names = ab(i.get_member(found, "groups"))?;
        Ok(Found { text, at, groups, names })
    }

    fn call(&self, i: &mut Interp, with: &Value, s: &LStr) -> Result<Value, Value> {
        let mut args = vec![Value::Str(self.text.clone())];
        args.extend(self.groups.iter().cloned());
        args.extend([Value::Num(self.at as f64), Value::Str(s.clone())]);
        if !matches!(self.names, Value::Undefined) {
            args.push(self.names.clone());
        }
        ab(i.call(with.clone(), Value::Undefined, &args))
    }

    /// GetSubstitution: `with`, `$` having a meaning in it.
    fn expand(&self, i: &mut Interp, s: &Text, with: &LStr) -> Result<LStr, Value> {
        let names = match &self.names {
            Value::Undefined | Value::Obj(_) => self.names.clone(),
            Value::Null => return Err(i.make_error("TypeError", "cannot convert null to object")),
            names => box_primitive(i, names.clone()),
        };
        let end = (self.at + crate::jstr::unit_len(&self.text)).min(s.len());
        let mut out = Joined::with_room(with.len());
        for part in parts(with, self.groups.len(), !matches!(names, Value::Undefined)) {
            match part {
                Part::Text(at) => out.push(&with[at]),
                Part::Match => out.push(&self.text),
                Part::Before => out.push(&s.piece(0, self.at)),
                Part::After => out.push(&s.piece(end, s.len())),
                Part::Group(n) => {
                    if let Value::Str(group) = &self.groups[n - 1] {
                        out.push(group);
                    }
                }
                Part::Named(name) => {
                    let group = ab(i.get_member(&names, &with[name]))?;
                    if !matches!(group, Value::Undefined) {
                        out.push(&ab(i.to_string(&group))?);
                    }
                }
            }
        }
        match out.finish(i)? {
            Value::Str(text) => Ok(text),
            _ => Ok(crate::jstr::empty()),
        }
    }
}

/// The constructor to make another RegExp like `this` with.
fn species_of(i: &mut Interp, this: &Value) -> Result<Value, Value> {
    let usual = i.extra_protos.get("%RegExpCtor%").cloned().map_or(Value::Undefined, Value::Obj);
    species_constructor(i, this, &usual)
}

pub(super) fn re_sym_matchall(i: &mut Interp, this: Value, a: &[Value]) -> Result<Value, Value> {
    require_regexp_this(i, &this, "[Symbol.matchAll]")?;
    let s = ab(i.to_string(&arg(a, 0)))?;
    if let Some(re) = usual(i, &this) {
        let (matcher, every, whole) = re.another(i);
        return Ok(create_regexp_string_iterator(i, matcher, s, every, whole));
    }
    let c = species_of(i, &this)?;
    let flags = flags_of(i, &this)?;
    let matcher = ab(i.construct(c, &[this.clone(), Value::Str(flags.clone())]))?;
    let last = ab(i.get_member(&this, "lastIndex"))?;
    let last = to_length_val(i, &last)?;
    set_throw(i, &matcher, "lastIndex", Value::Num(last as f64))?;
    Ok(create_regexp_string_iterator(i, matcher, s, flags.contains('g'), whole_characters(&flags)))
}

/// How many pieces `limit` lets `split` give (ToUint32).
pub(in crate::builtins) fn most_pieces(i: &mut Interp, limit: &Value) -> Result<usize, Value> {
    match limit {
        Value::Undefined => Ok(u32::MAX as usize),
        limit => Ok(crate::eval::to_int32(ab(i.to_number(limit))?) as u32 as usize),
    }
}

pub(super) fn re_sym_split(i: &mut Interp, this: Value, a: &[Value]) -> Result<Value, Value> {
    require_regexp_this(i, &this, "[Symbol.split]")?;
    let s = ab(i.to_string(&arg(a, 0)))?;
    let limit = arg(a, 1);
    if let Some(re) = usual(i, &this).filter(|_| !matches!(limit, Value::Obj(_))) {
        let limit = most_pieces(i, &limit)?;
        let made = re.split(i, &s, limit);
        return given(i, made);
    }
    let c = species_of(i, &this)?;
    let flags = flags_of(i, &this)?;
    let sticky = if flags.contains('y') { flags.clone() } else { format!("{flags}y").into() };
    let splitter = ab(i.construct(c, &[this.clone(), Value::Str(sticky)]))?;
    let limit = most_pieces(i, &limit)?;
    let mut all = Vec::new();
    if limit == 0 {
        return Ok(i.make_array(all));
    }
    // Positions are those of units.
    let text = i.re_texts.text(&s, false);
    let size = text.len();
    if size == 0 {
        if matches!(exec_on(i, &splitter, &s)?, Value::Null) {
            all.push(Value::Str(s));
        }
        return Ok(i.make_array(all));
    }
    let (mut from, mut at) = (0, 0);
    while at < size {
        set_throw(i, &splitter, "lastIndex", Value::Num(at as f64))?;
        let found = exec_on(i, &splitter, &s)?;
        let end = match found {
            Value::Null => from,
            _ => {
                let last = ab(i.get_member(&splitter, "lastIndex"))?;
                to_length_val(i, &last)?.min(size as u64) as usize
            }
        };
        if end == from {
            at = advance_string_index(at as u64, &s, whole_characters(&flags)) as usize;
            continue;
        }
        all.push(Value::Str(text.cut(from, at)));
        if all.len() == limit {
            return Ok(i.make_array(all));
        }
        (from, at) = (end, end);
        let n = ab(i.get_member(&found, "length"))?;
        for g in 1..to_length_val(i, &n)? {
            all.push(ab(i.get_member(&found, &g.to_string()))?);
            if all.len() == limit {
                return Ok(i.make_array(all));
            }
        }
    }
    all.push(Value::Str(text.cut(from, size)));
    Ok(i.make_array(all))
}
