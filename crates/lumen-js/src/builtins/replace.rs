//! Replacing parts of strings: `replace` and `replaceAll` with a string to look for, and what the same with a pattern
//! has in common with them.

use super::*;
use crate::bytecode::PreparedCall;
use crate::lstr::LStr;
use lumen_common::search;
use std::ops::Range;

/// A string that is put together from pieces.
pub(super) struct Joined {
    text: LStr,
    /// It would be longer than a string may be.
    over: bool,
}

impl Joined {
    pub fn with_room(bytes: usize) -> Joined {
        Joined { text: LStr::with_room(bytes.min(MAX_STR_LEN)), over: false }
    }

    #[inline]
    pub fn push(&mut self, piece: &str) {
        if self.text.len() + piece.len() > MAX_STR_LEN {
            self.over = true;
        } else {
            self.text.push(piece);
        }
    }

    /// The string, or `None` if it is too long.
    pub fn done(self) -> Option<Value> {
        if self.over {
            return None;
        }
        let text = self.text.fitted();
        if text.ascii_hint() {
            return Some(Value::Str(text));
        }
        // Halves of characters may have come together.
        Some(Value::Str(crate::jstr::canonicalize(&text).map_or(text, LStr::from)))
    }

    /// [`Joined::done`], or the error that it is too long.
    pub fn finish(self, i: &Interp) -> Result<Value, Value> {
        self.done().ok_or_else(|| too_long(i))
    }
}

pub(super) fn too_long(i: &Interp) -> Value {
    i.make_error("RangeError", "Invalid string length")
}

/// A part of a text that replaces a match, in which `$` can stand for something of that.
pub(super) enum Part {
    /// These bytes of the text itself.
    Text(Range<usize>),
    Match,
    Before,
    After,
    Group(usize),
    /// The group whose name these bytes are.
    Named(Range<usize>),
}

/// The parts of `text` for a match with `groups` groups, some of which may have names if it is `named`.
pub(super) fn parts(text: &str, groups: usize, named: bool) -> Vec<Part> {
    let b = text.as_bytes();
    let (mut all, mut from, mut at) = (Vec::new(), 0, 0);
    while let Some(k) = search::memchr(b'$', &b[at..]) {
        let dollar = at + k;
        at = dollar + 1;
        let (part, end) = match b.get(at) {
            Some(b'$') => (Part::Text(dollar..at), at + 1),
            Some(b'&') => (Part::Match, at + 1),
            Some(b'`') => (Part::Before, at + 1),
            Some(b'\'') => (Part::After, at + 1),
            Some(b'<') if named => {
                let Some(n) = search::memchr(b'>', &b[at + 1..]) else { continue };
                (Part::Named(at + 1..at + 1 + n), at + n + 2)
            }
            Some(d) if d.is_ascii_digit() => {
                let one = usize::from(d - b'0');
                let two = b.get(at + 1).filter(|d| d.is_ascii_digit()).map(|d| 10 * one + usize::from(d - b'0'));
                match two {
                    Some(n) if (1..=groups).contains(&n) => (Part::Group(n), at + 2),
                    _ if (1..=groups).contains(&one) => (Part::Group(one), at + 1),
                    _ => continue,
                }
            }
            _ => continue,
        };
        if from < dollar {
            all.push(Part::Text(from..dollar));
        }
        all.push(part);
        (from, at) = (end, end);
    }
    if from < b.len() {
        all.push(Part::Text(from..b.len()));
    }
    all
}

/// What there is instead of what was found.
enum With {
    Text(LStr, Vec<Part>),
    Call(PreparedCall),
}

impl With {
    fn of(i: &mut Interp, v: &Value) -> Result<With, Value> {
        if v.is_callable() {
            return Ok(With::Call(PreparedCall::new(i, v.clone(), Value::Undefined)));
        }
        let text = ab(i.to_string(v))?;
        let parts = parts(&text, 0, false);
        Ok(With::Text(text, parts))
    }

    /// Add what there is instead of the bytes `at` of `s`, which begin with the unit `unit`.
    fn put(&mut self, i: &mut Interp, out: &mut Joined, s: &LStr, at: Range<usize>, unit: impl FnOnce(&mut Interp) -> usize) -> Result<(), Value> {
        match self {
            With::Text(text, parts) => {
                for part in &*parts {
                    out.push(match part {
                        Part::Match => &s[at.clone()],
                        Part::Before => &s[..at.start],
                        Part::After => &s[at.end..],
                        Part::Text(at) | Part::Named(at) => &text[at.clone()],
                        Part::Group(_) => "",
                    });
                }
            }
            With::Call(f) => {
                let unit = Value::Num(unit(i) as f64);
                let given = ab(f.call(i, &mut [Value::Str(s.sub(&s[at])), unit, Value::Str(s.clone())]))?;
                match given {
                    Value::Str(text) => out.push(&text),
                    given => out.push(&ab(i.to_string(&given))?),
                }
            }
        }
        Ok(())
    }
}

/// `s` with `with` instead of `what`, wherever it is in `s` if `all`, else where it is first.
fn replaced(i: &mut Interp, s: &LStr, what: &LStr, mut with: With, all: bool) -> Result<Value, Value> {
    if !needle_bytewise(what) || all && what.is_empty() && !s.is_ascii() {
        return replaced_by_units(i, s, what, with, all);
    }
    let mut found = search::matches(s.as_bytes(), what.as_bytes()).take(if all { usize::MAX } else { 1 }).enumerate();
    let Some((_, first)) = found.next() else { return Ok(Value::Str(s.clone())) };
    let room = match &with {
        With::Text(text, _) => s.len() - what.len() + text.len(),
        With::Call(_) => s.len(),
    };
    let (mut out, mut from) = (Joined::with_room(room), 0);
    for (n, at) in std::iter::once((0, first)).chain(found) {
        ab(i.poll_native(n))?;
        out.push(&s[from..at]);
        from = at + what.len();
        with.put(i, &mut out, s, at..from, |i| i.unit_of_byte(s, at))?;
    }
    out.push(&s[from..]);
    out.finish(i)
}

/// Where `wanted` occurs in `units`, each time behind the end of the one before. An empty one is everywhere.
pub(super) fn in_units<'a>(units: &'a [u16], wanted: &'a [u16]) -> impl Iterator<Item = usize> + 'a {
    let mut from = 0;
    std::iter::from_fn(move || {
        let rest = units.get(from..)?;
        let at = from + if wanted.is_empty() { 0 } else { lumen_common::scan::utf16_find(rest, wanted)? };
        from = at + wanted.len().max(1);
        Some(at)
    })
}

/// [`replaced`] where what is looked for can begin or end within a character.
fn replaced_by_units(i: &mut Interp, s: &LStr, what: &LStr, mut with: With, all: bool) -> Result<Value, Value> {
    let (units, wanted) = (crate::jstr::units(s), crate::jstr::units(what));
    let text = |units: &[u16]| LStr::from(crate::jstr::from_units(units));
    let (mut out, mut from) = (Joined::with_room(s.len()), 0);
    for (n, at) in in_units(&units, &wanted).take(if all { usize::MAX } else { 1 }).enumerate() {
        ab(i.poll_native(n))?;
        let end = at + wanted.len();
        out.push(&text(&units[from..at]));
        match &mut with {
            With::Text(with, parts) => parts.iter().for_each(|part| match part {
                Part::Match => out.push(what),
                Part::Before => out.push(&text(&units[..at])),
                Part::After => out.push(&text(&units[end..])),
                Part::Text(at) | Part::Named(at) => out.push(&with[at.clone()]),
                Part::Group(_) => {}
            }),
            With::Call(f) => {
                let given = ab(f.call(i, &mut [Value::Str(what.clone()), Value::Num(at as f64), Value::Str(s.clone())]))?;
                out.push(&ab(i.to_string(&given))?);
            }
        }
        from = end;
    }
    out.push(&text(&units[from..]));
    out.finish(i)
}

/// What `of` makes of `args` if it is an object with a method for that, called as the well-known symbol `name`.
pub(super) fn asked(i: &mut Interp, of: &Value, name: &str, args: &[Value]) -> Result<Option<Value>, Value> {
    let Some(key) = well_known_key(i, name).filter(|_| matches!(of, Value::Obj(_))) else { return Ok(None) };
    let method = ab(i.get_member(of, &key))?;
    if matches!(method, Value::Undefined | Value::Null) {
        return Ok(None);
    }
    if !method.is_callable() {
        return Err(i.make_error("TypeError", format!("@@{name} is not callable")));
    }
    ab(i.call(method, of.clone(), args)).map(Some)
}

pub(crate) fn nf_string_replace(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    replace(i, &this, args, false)
}

pub(crate) fn nf_str_replace_all(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    replace(i, &this, args, true)
}

fn replace(i: &mut Interp, this: &Value, args: &[Value], all: bool) -> Result<Value, Value> {
    if matches!(this, Value::Undefined | Value::Null) {
        let name = if all { "replaceAll" } else { "replace" };
        return Err(i.make_error("TypeError", format!("String.prototype.{name} called on null or undefined")));
    }
    let (search, with) = (arg(args, 0), arg(args, 1));
    if regexp::usual(i, &search).is_some_and(|re| !all || re.global()) {
        return regexp::re_sym_replace(i, search, &[this.clone(), with]);
    }
    if all && arg_is_regexp(i, &search)? {
        let flags = ab(i.get_member(&search, "flags"))?;
        if matches!(flags, Value::Undefined | Value::Null) {
            return Err(i.make_error("TypeError", "regexp flags is null or undefined"));
        }
        if !ab(i.to_string(&flags))?.contains('g') {
            return Err(i.make_error("TypeError", "replaceAll must be called with a global RegExp"));
        }
    }
    if let Some(made) = asked(i, &search, "replace", &[this.clone(), with.clone()])? {
        return Ok(made);
    }
    let s = this_string(i, this)?;
    let what = ab(i.to_string(&search))?;
    let with = With::of(i, &with)?;
    replaced(i, &s, &what, with, all)
}

/// `replace` or, if `all`, `replaceAll` of a string where no code of the program runs for it.
#[cfg(feature = "jit")]
pub(super) fn quick_replace(i: &mut Interp, this: &Value, args: &[Value], all: bool) -> Option<Value> {
    let (Value::Str(s), [search, with]) = (this, args) else { return None };
    if matches!(with, Value::Obj(_)) {
        return None;
    }
    if matches!(search, Value::Obj(_)) {
        return regexp::usual::quick::replace(i, s, search, with, all);
    }
    let what = ab(i.to_string(search)).ok()?;
    let with = With::of(i, with).ok()?;
    let made = replaced(i, s, &what, with, all);
    i.unless_stopped(made)
}

#[cfg(test)]
mod tests {
    use super::{parts, Part};

    fn shown(text: &str, groups: usize, named: bool) -> String {
        let show = |p: &Part| match p {
            Part::Text(at) => text[at.clone()].to_string(),
            Part::Match => "[match]".into(),
            Part::Before => "[before]".into(),
            Part::After => "[after]".into(),
            Part::Group(n) => format!("[{n}]"),
            Part::Named(at) => format!("[{}]", &text[at.clone()]),
        };
        parts(text, groups, named).iter().map(show).collect()
    }

    #[test]
    fn dollars_stand_for_parts_of_a_match() {
        for (text, groups, named, want) in [
            ("", 3, true, ""),
            ("a", 0, false, "a"),
            ("$", 1, true, "$"),
            ("$$", 1, true, "$"),
            ("$$1", 1, true, "$1"),
            ("$$$1", 1, true, "$[1]"),
            ("a$&b$`c$'d", 0, false, "a[match]b[before]c[after]d"),
            ("$0$1$2$3$10$11$01$001", 2, false, "$0[1][2]$3[1]0[1]1[1]$001"),
            ("$10$11$12", 11, false, "[10][11][1]2"),
            ("$<x>$<$<>$1", 1, true, "[x][$<][1]"),
            ("$<x>$<$<>$1", 1, false, "$<x>$<$<>[1]"),
            ("$<x$1", 1, true, "$<x[1]"),
            ("é$é$1é", 1, false, "é$é[1]é"),
        ] {
            assert_eq!(shown(text, groups, named), want, "{text} for {groups} groups");
        }
    }
}
