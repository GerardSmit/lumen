//! The methods of strings and RegExps that take patterns, for a RegExp to which the program added nothing. While the
//! methods that it inherits are the language's own ([`Patterns::usual`]), nobody can tell how they read what they need
//! of it and in which order, so that there is only to match and to make what they give.

use super::replace::{parts, too_long, Joined, Part};
use super::*;
use crate::bytecode::PreparedCall;
use crate::lstr::LStr;
use crate::regex::{BacktrackLimit, Places, Regex, Runner, Text};
use crate::value::PackedValue;
use lumen_common::regex::ExecOptions;

/// Why there is no result.
pub(in crate::builtins) enum Stop {
    Limit(BacktrackLimit),
    /// The result would be longer than a string may be.
    Long,
}

impl From<BacktrackLimit> for Stop {
    fn from(limit: BacktrackLimit) -> Stop {
        Stop::Limit(limit)
    }
}

type Made = Result<Value, Stop>;

/// What a method gives, or throws.
pub(super) fn given<T>(i: &mut Interp, made: Result<T, Stop>) -> Result<T, Value> {
    made.map_err(|stop| match stop {
        Stop::Limit(limit) => backtrack_error(i, limit),
        Stop::Long => too_long(i),
    })
}

/// A RegExp with no properties beside `lastIndex`, which is a number that can be written.
pub(in crate::builtins) struct Bare<'a> {
    object: &'a Gc,
    re: Rc<Regex>,
    last: f64,
}

/// `v` if it is such a RegExp of the realm.
#[inline(always)]
pub(super) fn bare<'a>(i: &Interp, v: &'a Value) -> Option<Bare<'a>> {
    let Value::Obj(object) = v else { return None };
    let b = object.try_borrow().ok()?;
    let Callable::Pattern(re) = &b.call else { return None };
    // The shape tells of the prototype as well, and of the attributes.
    if b.props.shape_of_keys() != i.patterns.as_deref()?.template.shape_of_keys() {
        return None;
    }
    let Value::Num(last) = b.props.data_at(0)? else { return None };
    Some(Bare { object, re: re.clone(), last })
}

/// [`bare`] while the methods that `v` inherits are the language's own.
#[inline(always)]
pub(in crate::builtins) fn usual<'a>(i: &Interp, v: &'a Value) -> Option<Bare<'a>> {
    bare(i, v).filter(|_| i.patterns.as_deref().is_some_and(|all| all.usual(i)))
}

/// The numbers of a match that are of use: where it starts and ends, and the same of its groups.
type Found = [u32];

impl Bare<'_> {
    pub fn global(&self) -> bool {
        self.re.global
    }

    /// Another RegExp like it that goes on from the same place, and whether it finds every match and takes whole
    /// characters.
    pub fn another(&self, i: &Interp) -> (Value, bool, bool) {
        let made = i.new_regexp(self.re.clone());
        if let (Value::Obj(o), true) = (&made, self.last != 0.0) {
            let last = crate::interpreter::length_of_number(self.last) as f64;
            o.borrow_mut().props.write_data_slot(0, &Value::Num(last));
        }
        (made, self.re.global, self.re.flags.contains(['u', 'v']))
    }

    fn set_last(&self, to: usize) {
        let to = to as f64;
        if self.last.to_bits() != to.to_bits() {
            self.object.borrow_mut().props.write_data_slot(0, &Value::Num(to));
        }
    }

    /// Match once as `exec` does, and give what `with` makes of the match.
    #[inline(always)]
    fn once<T>(&self, i: &mut Interp, s: &LStr, with: impl FnOnce(&Interp, &Text, Places) -> T) -> Result<Option<T>, Stop> {
        i.matching(|i, run| self.once_with(i, run, s, with))
    }

    #[inline(always)]
    fn once_with<T>(&self, i: &mut Interp, run: &mut Runner, s: &LStr, with: impl FnOnce(&Interp, &Text, Places) -> T) -> Result<Option<T>, Stop> {
        let re = &*self.re;
        let (text, moves) = (i.re_texts.text(s, re.unicode), re.global || re.sticky);
        let from = if moves { crate::interpreter::length_of_number(self.last) } else { 0 };
        let found = match from {
            0 => text.exec(run, re, &re.from(0))?,
            _ if from > text.unit_of(text.len()) as u64 => None,
            _ => text.exec(run, re, &re.from(text.element_of(from as usize)))?,
        };
        let Some(m) = found else {
            if moves {
                self.set_last(0);
            }
            return Ok(None);
        };
        let (at, end) = m.whole();
        if moves {
            self.set_last(text.unit_of(end));
        }
        i.note_match(&self.re, s, at);
        Ok(Some(with(i, &text, m)))
    }

    /// Match again and again, each time from the end of the match before it on, and give `each` what is found.
    #[inline]
    fn every(&self, i: &mut Interp, s: &LStr, text: &Text, mut each: impl FnMut(Places)) -> Result<(), Stop> {
        i.matching(|i, run| {
            let (mut at, mut last) = (0, None);
            while let Some(m) = text.exec(run, &self.re, &self.re.from(at))? {
                let (from, to) = m.whole();
                each(m);
                last = Some(from);
                at = to + usize::from(from == to);
            }
            if let Some(at) = last {
                i.note_match(&self.re, s, at);
            }
            Ok(())
        })
    }

    #[inline(always)]
    fn find(&self, i: &mut Interp, s: &LStr) -> Result<Option<Gc>, Stop> {
        self.once(i, s, |i, text, m| match_object(i, &self.re, text, s, &m))
    }

    pub fn exec(&self, i: &mut Interp, s: &LStr) -> Made {
        Ok(self.find(i, s)?.map_or(Value::Null, Value::Obj))
    }

    #[inline(always)]
    pub fn test(&self, i: &mut Interp, s: &LStr) -> Result<bool, Stop> {
        Ok(self.once(i, s, |_, _, _| ())?.is_some())
    }

    /// `s.match(re)`
    pub fn match_in(&self, i: &mut Interp, s: &LStr) -> Made {
        if !self.re.global {
            return self.exec(i, s);
        }
        let (text, mut all) = (i.re_texts.text(s, self.re.unicode), Vec::new());
        self.every(i, s, &text, |m| {
            let (from, to) = m.whole();
            all.push(Value::Str(text.cut(from, to)));
        })?;
        self.set_last(0);
        Ok(if all.is_empty() { Value::Null } else { i.make_array(all) })
    }

    /// Whether `s.match(re)` finds something, after which all is as that leaves it.
    pub fn matches_in(&self, i: &mut Interp, s: &LStr) -> Result<bool, Stop> {
        if !self.re.global {
            return self.test(i, s);
        }
        let (text, mut some) = (i.re_texts.text(s, self.re.unicode), false);
        self.every(i, s, &text, |_| some = true)?;
        self.set_last(0);
        Ok(some)
    }

    /// `s.search(re)`
    pub fn search(&self, i: &mut Interp, s: &LStr) -> Made {
        let text = i.re_texts.text(s, self.re.unicode);
        let found = i.matching(|_, run| text.exec(run, &self.re, &self.re.from(0)).map(|m| m.map(|m| m.whole().0)))?;
        let Some(at) = found else { return Ok(Value::Num(-1.0)) };
        i.note_match(&self.re, s, at);
        Ok(Value::Num(text.unit_of(at) as f64))
    }

    /// The matches in `s` that `s.replace(re, …)` replaces, one after another in `all`, with `width` numbers of each.
    fn to_replace(&self, i: &mut Interp, s: &LStr, width: usize, all: &mut Vec<u32>) -> Result<(), Stop> {
        let mut add = |m: Places| all.extend_from_slice(&m.numbers()[..width]);
        if !self.re.global {
            self.once(i, s, |_, _, m| add(m))?;
            return Ok(());
        }
        let text = i.re_texts.text(s, self.re.unicode);
        self.every(i, s, &text, add)?;
        self.set_last(0);
        Ok(())
    }

    /// `s.replace(re, with)`
    pub fn replace(&self, i: &mut Interp, s: &LStr, with: &LStr) -> Made {
        let re = &*self.re;
        let special = with.as_bytes().contains(&b'$');
        let parts = if special { parts(with, re.ngroups, !re.names.is_empty()) } else { Vec::new() };
        let width = if special { 2 * (re.ngroups + 1) } else { 2 };
        let mut all = std::mem::take(&mut i.re_found);
        all.clear();
        self.to_replace(i, s, width, &mut all)?;
        let made = if all.is_empty() { Some(Value::Str(s.clone())) } else { self.put(i, s, with, special.then_some(&parts), all.chunks_exact(width)) };
        i.re_found = all;
        made.ok_or(Stop::Long)
    }

    /// `s` with `with`, or its `parts` if it has some for matches, instead of `all` that was found.
    fn put<'f>(&self, i: &mut Interp, s: &LStr, with: &LStr, parts: Option<&Vec<Part>>, all: impl ExactSizeIterator<Item = &'f Found> + Clone) -> Option<Value> {
        let text = i.re_texts.text(s, self.re.unicode);
        // Exact but for parts of matches and what is not ASCII.
        let gone = if s.len() == text.len() { all.clone().map(|m| (m[1] - m[0]) as usize).sum() } else { 0 };
        let mut out = Joined::with_room((s.len() - gone).saturating_add(all.len().saturating_mul(with.len())));
        let mut from = 0;
        for m in all {
            let (at, end) = (m[0] as usize, m[1] as usize);
            out.push(&text.piece(from, at));
            from = end;
            let Some(parts) = parts else {
                out.push(with);
                continue;
            };
            let m = Places::of(m);
            for part in parts {
                let (from, to) = match part {
                    Part::Text(at) => {
                        out.push(&with[at.clone()]);
                        continue;
                    }
                    Part::Match => (at, end),
                    Part::Before => (0, at),
                    Part::After => (end, text.len()),
                    Part::Group(n) => m.get(*n).unwrap_or_default(),
                    Part::Named(name) => named(&self.re, &with[name.clone()], &m).unwrap_or_default(),
                };
                out.push(&text.piece(from, to));
            }
        }
        out.push(&text.piece(from, text.len()));
        out.done()
    }

    /// `s.replace(re, with)` where `with` is a function, which is called when all matches were found.
    pub fn replace_with(&self, i: &mut Interp, s: &LStr, with: &Value) -> Result<Value, Value> {
        let (re, mut all) = (&*self.re, Vec::new());
        let width = 2 * (re.ngroups + 1);
        let found = self.to_replace(i, s, width, &mut all);
        given(i, found)?;
        if all.is_empty() {
            return Ok(Value::Str(s.clone()));
        }
        let mut call = PreparedCall::new(i, with.clone(), Value::Undefined);
        let (mut out, mut from, mut args) = (Joined::with_room(s.len()), 0, Vec::with_capacity(re.ngroups + 4));
        for m in all.chunks_exact(width) {
            let (at, end) = (m[0] as usize, m[1] as usize);
            let m = Places::of(m);
            {
                let text = i.re_texts.text(s, re.unicode);
                out.push(&text.piece(from, at));
                args.clear();
                args.extend((0..=re.ngroups).map(|g| group(&text, &m, g)));
                args.push(Value::Num(text.unit_of(at) as f64));
                args.push(Value::Str(s.clone()));
                if !re.names.is_empty() {
                    args.push(groups(i, re, |g| group(&text, &m, g), &m));
                }
            }
            from = end;
            match ab(call.call(i, &mut args))? {
                Value::Str(with) => out.push(&with),
                with => out.push(&ab(i.to_string(&with))?),
            }
        }
        let text = i.re_texts.text(s, re.unicode);
        out.push(&text.piece(from, text.len()));
        out.finish(i)
    }

    /// `s.split(re, limit)`
    pub fn split(&self, i: &mut Interp, s: &LStr, limit: usize) -> Made {
        let all = if limit == 0 { Vec::new() } else { i.matching(|i, run| self.pieces(i, run, s, limit))? };
        Ok(i.make_array(all))
    }

    /// The language has a RegExp that matches only where it is tried do this, one element after another. A search finds
    /// the first place where that one matches.
    fn pieces(&self, i: &mut Interp, run: &mut Runner, s: &LStr, limit: usize) -> Result<Vec<Value>, Stop> {
        let text = i.re_texts.text(s, self.re.unicode);
        let (size, mut all) = (text.len(), Vec::new());
        let (mut from, mut at, mut last) = (0, 0, None);
        while at < size || size == 0 {
            let Some(m) = text.exec(run, &self.re, &ExecOptions::search(at))? else { break };
            let (start, end) = m.whole();
            if start >= size && size != 0 {
                break;
            }
            last = Some(start);
            if size == 0 {
                i.note_match(&self.re, s, start);
                return Ok(all);
            }
            if end == from {
                at = start + 1;
                continue;
            }
            all.push(Value::Str(text.cut(from, start)));
            (from, at) = (end, end);
            all.extend((1..=m.groups()).map(|g| group(&text, &m, g)));
            if all.len() >= limit {
                break;
            }
        }
        if let Some(at) = last {
            i.note_match(&self.re, s, at);
        }
        if all.len() < limit {
            all.push(Value::Str(text.cut(from, size)));
        }
        all.truncate(limit);
        Ok(all)
    }
}

impl Interp {
    /// Do with the memory for matching what `with` does.
    #[inline(always)]
    pub(super) fn matching<T>(&mut self, with: impl FnOnce(&mut Interp, &mut Runner) -> T) -> T {
        let mut run = std::mem::take(&mut self.re_run);
        let made = with(self, &mut run);
        self.re_run = run;
        made
    }

    /// See [`Patterns::note`].
    #[inline]
    pub(super) fn note_match(&self, re: &Rc<Regex>, s: &LStr, at: usize) {
        if let Some(all) = &self.patterns {
            all.note(re, s, at);
        }
    }
}

/// The text of the group `g` of a match, undefined if it is not set.
#[inline]
fn group(text: &Text, m: &Places, g: usize) -> Value {
    m.get(g).map_or(Value::Undefined, |(from, to)| Value::Str(text.cut(from, to)))
}

/// The one of the groups called `name` that is set.
fn named(re: &Regex, name: &str, m: &Places) -> Option<(usize, usize)> {
    re.names.iter().filter(|(n, _)| n == name).find_map(|&(_, g)| m.get(g))
}

/// The object with a property for each name of groups, whose value `of` gives for the one of them that is set.
fn groups(i: &Interp, re: &Regex, of: impl Fn(usize) -> Value, m: &Places) -> Value {
    let o = i.new_object();
    o.borrow_mut().set_proto(None);
    for (n, (name, _)) in re.names.iter().enumerate() {
        if re.names[..n].iter().any(|(before, _)| before == name) {
            continue;
        }
        let set = re.names.iter().filter(|(other, _)| other == name).find(|&&(_, g)| m.get(g).is_some());
        set_data(&o, name, set.map_or(Value::Undefined, |&(_, g)| of(g)));
    }
    Value::Obj(o)
}

/// What `exec` gives for the match `m` of `re` in `s`.
pub(super) fn match_object(i: &Interp, re: &Regex, text: &Text, s: &LStr, m: &Places) -> Gc {
    let named = |of: &dyn Fn(usize) -> Value| if re.names.is_empty() { Value::Undefined } else { groups(i, re, of, m) };
    let index = Value::Num(text.unit_of(m.whole().0) as f64);
    let texts = named(&|g| group(text, m, g));
    // Each kind of value is packed where it is known.
    let word = |g| match m.get(g) {
        Some((from, to)) => PackedValue::pack(Value::Str(text.cut(from, to))),
        None => PackedValue::pack(Value::Undefined),
    };
    let made = i.make_exec_result((0..m.groups() + 1).map(word), index, Value::Str(s.clone()), texts);
    if re.indices {
        let ends = |g| {
            let of = |at| Value::Num(text.unit_of(at) as f64);
            m.get(g).map_or(Value::Undefined, |(from, to)| i.make_array(vec![of(from), of(to)]))
        };
        let indices = i.make_array((0..m.groups() + 1).map(ends).collect());
        if let Value::Obj(o) = &indices {
            set_data(o, "groups", named(&ends));
        }
        set_data(&made, "indices", indices);
    }
    made
}

/// The usual case of the natives, for calls that need no frame. A call that would throw is left to the native itself.
#[cfg(feature = "jit")]
pub(in crate::builtins) mod quick {
    use super::*;

    fn unless<T>(made: Result<T, Stop>) -> Option<T> {
        made.map_err(|_| crate::regex::take_abort()).ok()
    }

    /// What `args` say to match, if it is no object.
    #[inline(always)]
    fn with_text<T>(i: &mut Interp, args: &[Value], f: impl FnOnce(&mut Interp, &LStr) -> Option<T>) -> Option<T> {
        match args.first()? {
            Value::Str(s) => f(i, s),
            Value::Obj(_) | Value::Sym(_) => None,
            v => {
                let s = i.to_string(v).ok()?;
                f(i, &s)
            }
        }
    }

    // These run as a part of what calls them, for a value that goes through memory in parts is waited for.
    #[inline(always)]
    pub fn exec(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
        let re = bare(i, this)?;
        with_text(i, args, |i, s| unless(re.find(i, s))).map(|found| found.map_or(Value::Null, Value::Obj))
    }

    #[inline(always)]
    pub fn test(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
        let re = usual(i, this)?;
        with_text(i, args, |i, s| unless(re.test(i, s))).map(Value::Bool)
    }

    /// Whether [`exec`] finds something.
    #[inline(always)]
    pub fn matches(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
        let re = bare(i, this)?;
        with_text(i, args, |i, s| unless(re.test(i, s))).map(Value::Bool)
    }

    /// Whether [`string_match`] finds something.
    pub fn string_matches(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
        let Value::Str(s) = this else { return None };
        unless(usual(i, args.first()?)?.matches_in(i, s)).map(Value::Bool)
    }

    pub fn string_match(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
        let Value::Str(s) = this else { return None };
        unless(usual(i, args.first()?)?.match_in(i, s))
    }

    pub fn search(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
        let Value::Str(s) = this else { return None };
        unless(usual(i, args.first()?)?.search(i, s))
    }

    /// `s.replace(re, with)`, or with `all` `s.replaceAll(re, with)`.
    pub fn replace(i: &mut Interp, s: &LStr, re: &Value, with: &Value, all: bool) -> Option<Value> {
        let re = usual(i, re).filter(|re| !all || re.global())?;
        with_text(i, std::slice::from_ref(with), |i, with| unless(re.replace(i, s, with)))
    }

    /// `s.split(re, limit)`
    pub fn split(i: &mut Interp, s: &LStr, re: &Value, limit: &Value) -> Option<Value> {
        let limit = match limit {
            Value::Undefined => u32::MAX,
            Value::Num(n) => crate::eval::to_int32(*n) as u32,
            _ => return None,
        };
        unless(usual(i, re)?.split(i, s, limit as usize))
    }
}
