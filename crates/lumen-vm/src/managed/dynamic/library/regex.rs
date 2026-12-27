//! Regular expressions, over the shared engine of `lumen_common::regex` (ids 464..=479).
//!
//! Positions are text units of the module: UTF-16 units, code points or bytes. The matcher sees
//! UTF-16 text as units, or as code points when the expression has the `u` or `v` flag.
use super::*;
use alloc::rc::Rc;
use alloc::vec;
use super::super::table::{Cursor, Shape};
use lumen_common::regex::{js, sre, BacktrackLimit, Dialect, ExecOptions, Mode, Places, Regex as Program, Runner};
use lumen_common::smuggle;

/// The native payload of a regular expression value.
pub(in crate::managed) struct Compiled {
    program: Program,
    runner: core::cell::Cell<Runner>,
    source: Value,
    flags: Value,
    unicode: bool,
    sticky: bool,
    indices: bool,
    global: bool,
    last: core::cell::Cell<usize>,
}

impl Compiled {
    pub(in crate::managed) fn edges(&self) -> impl Iterator<Item = &Value> {
        [&self.source, &self.flags].into_iter()
    }
}

#[inline(never)]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    match id {
        I::RegexCompile => compile(ctx, args),
        I::RegexBuild => build(ctx, args),
        I::RegexExec => exec(ctx, args),
        I::RegexTest => test(ctx, args),
        I::RegexReplace => replace(ctx, args),
        I::RegexSplit => split(ctx, args),
        I::RegexMatchAll => match_all(ctx, args),
        I::RegexSource => parts(ctx, args, |c| c.source.clone()),
        I::RegexFlags => parts(ctx, args, |c| c.flags.clone()),
        _ => ctx.raise(UNSUPPORTED),
    }
}

/// The literal form of an expression: `/source/flags`.
pub(in crate::managed::dynamic) fn literal(ctx: &Context, v: &Value) -> Option<Vec<u8>> {
    with(v, |c| {
        let mut out = alloc::vec![b'/'];
        out.extend_from_slice(ctx.text_of(&c.source)?.bytes());
        out.push(b'/');
        out.extend_from_slice(ctx.text_of(&c.flags)?.bytes());
        Some(out)
    }).flatten()
}

fn with<T>(v: &Value, f: impl FnOnce(&Compiled) -> T) -> Option<T> {
    match &v.payload()?.try_borrow().ok()?.kind {
        Kind::Dynamic(Object::Regex(c)) => Some(f(c)),
        _ => None,
    }
}

/// Whether a match starts at the stored position (a global or sticky expression), and that position.
pub(super) fn position(v: &Value) -> Option<(bool, usize)> {
    with(v, |c| (c.global || c.sticky, c.last.get()))
}

pub(super) fn global(v: &Value) -> bool { with(v, |c| c.global).unwrap_or(false) }

fn store_position(v: &Value, at: usize) {
    let _ = with(v, |c| c.last.set(at));
}

impl Context {
    /// An assignment to the position of a regular expression.
    pub(in crate::managed::dynamic) fn regex_assign(&self, on: &Value, key: &Value, value: &Value) -> Option<Res<()>> {
        with(on, |_| ())?;
        let name = self.display(key, false).ok()?;
        if name != "lastIndex" { return Some(self.raise(TYPE)); }
        let at = match self.to_int(value) { Ok(n) => usize::try_from(n).unwrap_or(0), Err(e) => return Some(Err(e)) };
        store_position(on, at);
        Some(Ok(()))
    }
}

fn parts(ctx: &Context, args: &[Value], pick: impl FnOnce(&Compiled) -> Value) -> Res<Value> {
    match with(&arg(args, 0), pick) {
        Some(v) => Ok(v),
        None => ctx.raise(TYPE),
    }
}

// ---- subjects ---------------------------------------------------------------------------------

/// The elements of a text the matcher runs over, and where each begins in text units.
#[derive(Clone)]
enum Subject {
    /// Text whose elements are its bytes.
    Bytes(Text),
    Wide { elems: Vec<u32>, offsets: Option<Vec<usize>> },
}

impl Subject {
    fn new(ctx: &Context, text: &Text, unicode: bool) -> Res<Self> {
        if text.mode == BYTES || text.ascii() { return Ok(Self::Bytes(text.clone())); }
        let Some(s) = text.str() else { return ctx.raise(ENCODING) };
        let mut elems: Vec<u32> = Vec::new();
        reserve(ctx, &mut elems, text.bytes().len())?;
        if text.mode != UTF16 {
            elems.extend(smuggle::code_points(s));
            return Ok(Self::Wide { elems, offsets: None });
        }
        let units = smuggle::utf16_units(s);
        if !unicode {
            elems.extend(units.iter().map(|&u| u32::from(u)));
            return Ok(Self::Wide { elems, offsets: None });
        }
        let mut offsets = Vec::new();
        reserve(ctx, &mut offsets, units.len() + 1)?;
        let (mut at, mut astral) = (0, false);
        while at < units.len() {
            offsets.push(at);
            let high = u32::from(units[at]);
            match units.get(at + 1).map(|&l| u32::from(l)) {
                Some(low) if (0xD800..0xDC00).contains(&high) && (0xDC00..0xE000).contains(&low) => {
                    elems.push(0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00));
                    astral = true;
                    at += 2;
                }
                _ => {
                    elems.push(high);
                    at += 1;
                }
            }
        }
        offsets.push(units.len());
        Ok(Self::Wide { elems, offsets: astral.then_some(offsets) })
    }

    fn len(&self) -> usize {
        match self {
            Self::Bytes(t) => t.bytes().len(),
            Self::Wide { elems, .. } => elems.len(),
        }
    }

    /// The text unit at which element `e` begins.
    fn unit(&self, e: usize) -> usize {
        match self {
            Self::Wide { offsets: Some(o), .. } => o.get(e).copied().unwrap_or_else(|| o.last().copied().unwrap_or(0)),
            _ => e,
        }
    }

    /// The first element that begins at or after text unit `u`.
    fn element(&self, u: usize) -> usize {
        match self {
            Self::Wide { offsets: Some(o), .. } => match o.binary_search(&u) {
                Ok(k) => k,
                Err(k) => k.min(self.len()),
            },
            _ => u.min(self.len()),
        }
    }

    /// The characters of a pattern read from this subject.
    fn characters(&self) -> Vec<char> {
        match self {
            Self::Bytes(t) => t.bytes().iter().map(|&b| char::from(b)).collect(),
            Self::Wide { elems, .. } => elems.iter().map(|&c| js::elem_of_cp(c)).collect(),
        }
    }
}

// ---- compilation ------------------------------------------------------------------------------

fn compile(ctx: &Context, args: &[Value]) -> Res<Value> {
    let given = arg(args, 0);
    let copied = with(&given, |c| (c.source.clone(), c.flags.clone()));
    let (source, inherited) = match copied {
        Some((s, f)) => (s, Some(f)),
        None => (text_value(ctx, &given)?, None),
    };
    let flag_text = match opt(args, 1).or(inherited.as_ref()) {
        Some(v) => ctx.display(v, false)?,
        None => String::new(),
    };
    let Ok(flags) = js::Flags::parse(&flag_text) else { return ctx.raise(abi::MALFORMED) };
    let Some(text) = ctx.text_of(&source) else { return ctx.raise(TYPE) };
    let pattern = Subject::new(ctx, &text, flags.unicode)?.characters();
    let Ok(program) = js::compile(pattern, &flags) else { return ctx.raise(abi::MALFORMED) };
    let compiled = Compiled {
        program, runner: Default::default(), source, flags: ctx.new_text(&flags.canonical)?,
        unicode: flags.unicode, sticky: flags.sticky, indices: flags.has_indices,
        global: flags.global, last: core::cell::Cell::new(0),
    };
    ctx.object(Object::Regex(ctx.boxed(compiled)?))
}

fn build(ctx: &Context, args: &[Value]) -> Res<Value> {
    let mut code = Vec::new();
    for word in snapshot(ctx, &arg(args, 0))? {
        let Ok(word) = u32::try_from(ctx.to_int(&word)?) else { return ctx.raise(abi::DOMAIN) };
        ctx.push(&mut code, word)?;
    }
    let Ok(groups) = usize::try_from(int_arg(ctx, args, 1)?) else { return ctx.raise(abi::DOMAIN) };
    let program = match sre::build(&code, groups) {
        Ok(p) => p,
        Err(sre::SreError::Invalid) => return ctx.raise(abi::MALFORMED),
        Err(sre::SreError::Limit(_)) => return ctx.raise(abi::STACK_LIMIT),
    };
    let compiled = Compiled {
        program, runner: Default::default(), source: ctx.new_text("")?, flags: ctx.new_text("")?,
        unicode: false, sticky: false, indices: true, global: false, last: core::cell::Cell::new(0),
    };
    ctx.object(Object::Regex(ctx.boxed(compiled)?))
}

// ---- matching ---------------------------------------------------------------------------------

/// A regular expression applied to one text.
#[derive(Clone)]
struct Run {
    regex: Value,
    text: Value,
    subject: Subject,
    names: Vec<(String, usize)>,
    groups: usize,
    sticky: bool,
    indices: bool,
    /// An empty match does not move the next search on: it only may not be empty there again.
    retries_empty: bool,
}

fn prepare(ctx: &Context, regex: &Value, text: &Value, named: bool) -> Res<Run> {
    let shape = with(regex, |c| {
        let names = if named { c.program.names.clone() } else { Vec::new() };
        (c.unicode, c.sticky, c.indices, c.program.options().dialect == Dialect::Python, names, c.program.ngroups)
    });
    let Some((unicode, sticky, indices, retries_empty, names, groups)) = shape else { return ctx.raise(TYPE) };
    let text = text_value(ctx, text)?;
    let Some(t) = ctx.text_of(&text) else { return ctx.raise(TYPE) };
    let subject = Subject::new(ctx, &t, unicode)?;
    Ok(Run { regex: regex.clone(), text, subject, names, groups, sticky, indices, retries_empty })
}

/// The portable engine has no thread-local scratch space. Lend the expression's runner
/// to one operation without holding a payload borrow while it builds the result.
struct Matcher<'a> {
    run: &'a Run,
    runner: Runner,
}

impl Drop for Matcher<'_> {
    fn drop(&mut self) {
        let _ = with(&self.run.regex, |c| c.runner.set(core::mem::take(&mut self.runner)));
    }
}

impl Matcher<'_> {
    fn following(&mut self, ctx: &Context, next: &mut (usize, bool)) -> Res<Option<Places<'_>>> {
        let run = self.run;
        let (start, must_advance) = *next;
        if start > run.subject.len() { return Ok(None); }
        let opts = ExecOptions { start, end: None, mode: run.default_mode(), must_advance };
        let Some(found) = self.search(ctx, opts)? else { return Ok(None) };
        *next = run.after(found.whole());
        Ok(Some(found))
    }

    fn search(&mut self, ctx: &Context, opts: ExecOptions) -> Res<Option<Places<'_>>> {
        let (runner, subject) = (&mut self.runner, &self.run.subject);
        match with(&self.run.regex, move |c| match (subject, runner) {
            (Subject::Bytes(t), r) => r.exec(&c.program, t.bytes(), &opts),
            (Subject::Wide { elems, .. }, r) => r.exec(&c.program, &elems[..], &opts),
        }) {
            Some(Ok(found)) => Ok(found),
            Some(Err(BacktrackLimit)) => ctx.raise(abi::STACK_LIMIT),
            None => ctx.raise(TYPE),
        }
    }
}

impl Run {
    fn matcher(&self) -> Matcher<'_> {
        Matcher { run: self, runner: with(&self.regex, |c| c.runner.take()).unwrap_or_default() }
    }

    fn default_mode(&self) -> Mode {
        if self.sticky { Mode::Match } else { Mode::Search }
    }

    /// The text units covered by a span of elements.
    fn units(&self, span: (usize, usize)) -> (usize, usize) {
        (self.subject.unit(span.0), self.subject.unit(span.1))
    }

    fn slice(&self, ctx: &Context, span: Option<(usize, usize)>) -> Res<Value> {
        match span {
            Some(s) => {
                // Every byte of such a subject is a unit and a character.
                if let Subject::Bytes(t) = &self.subject {
                    if s != (0, t.bytes().len()) { return super::super::text::cut(ctx, t.mode, &t.bytes()[s.0..s.1]); }
                }
                let (from, to) = self.units(s);
                ctx.text_slice(&self.text, from, to)
            }
            None => Ok(Value::NIL),
        }
    }

    /// Where the search after a match goes on, and whether it may not find an empty match there.
    fn after(&self, (start, end): (usize, usize)) -> (usize, bool) {
        if end != start { (end, false) } else if self.retries_empty { (end, true) } else { (end + 1, false) }
    }

    /// Every match from element `from`, at most `limit`.
    fn scan(&self, ctx: &Context, from: usize, limit: usize, mut each: impl FnMut(Places<'_>) -> Res<()>) -> Res<usize> {
        let mut matcher = self.matcher();
        let mut count = 0;
        let mut next = (from, false);
        while count < limit {
            let Some(found) = matcher.following(ctx, &mut next)? else { break };
            each(found)?;
            count += 1;
        }
        Ok(count)
    }

    fn captures(&self, ctx: &Context, found: Places<'_>) -> Res<Vec<Value>> {
        let mut texts = Vec::new();
        reserve(ctx, &mut texts, found.groups() + 1)?;
        for group in 0..=found.groups() { texts.push(self.slice(ctx, found.get(group))?); }
        Ok(texts)
    }

    /// The captures by group name, or NIL when the expression has no named groups.
    fn named(&self, ctx: &Context, texts: &[Value]) -> Res<Value> {
        if self.names.is_empty() { return Ok(Value::NIL); }
        let table = record(ctx)?;
        for (name, group) in &self.names {
            let key = ctx.new_text(name)?;
            if ctx.raw_get(&table, &key)?.is_some_and(|v| !v.is_nil()) { continue; }
            ctx.raw_set(&table, key, texts.get(*group).cloned().unwrap_or(Value::NIL))?;
        }
        Ok(table)
    }

    fn parts(&self, ctx: &Context, found: Places<'_>) -> Res<(Vec<Value>, Value, Value)> {
        let texts = self.captures(ctx, found)?;
        let groups = self.named(ctx, &texts)?;
        let spans = if self.indices {
            let mut pairs = Vec::new();
            reserve(ctx, &mut pairs, found.groups() + 1)?;
            for group in 0..=found.groups() {
                pairs.push(match found.get(group) {
                    Some(s) => {
                        let (from, to) = self.units(s);
                        sequence(ctx, vec![index_out(ctx, from), int_out(ctx, to as i64)])?
                    }
                    None => Value::NIL,
                });
            }
            let by_name = self.named(ctx, &pairs)?;
            let list = sequence(ctx, pairs)?;
            if !by_name.is_nil() { ctx.raw_set(&list, ctx.new_text("groups")?, by_name)?; }
            list
        } else {
            Value::NIL
        };
        Ok((texts, groups, spans))
    }

    /// `[captures, index, end, groups, spans]`.
    fn record(&self, ctx: &Context, found: Places<'_>) -> Res<Value> {
        let (texts, groups, spans) = self.parts(ctx, found)?;
        let (from, to) = self.units(found.whole());
        let (index, end) = (index_out(ctx, from), int_out(ctx, to as i64));
        sequence(ctx, vec![sequence(ctx, texts)?, index, end, groups, spans])
    }

    fn fields(&self) -> &'static [&'static str] {
        if self.indices { &["index", "input", "groups", "indices"] } else { &["index", "input", "groups"] }
    }

    fn result(&self, ctx: &Context, found: Places<'_>, shape: Option<&Rc<Shape>>) -> Res<Value> {
        let (texts, groups, spans) = self.parts(ctx, found)?;
        let index = index_out(ctx, self.subject.unit(found.whole().0));
        let values = [index, self.text.clone(), groups, spans];
        if let Some(shape) = shape {
            let mut list = ctx.fielded_table(abi::LIST, shape, shape.names.len())?;
            list.items = texts.into();
            list.fill(values.into_iter().take(shape.names.len()));
            return ctx.new_fielded(list);
        }
        let list = sequence(ctx, texts)?;
        for (&name, value) in self.fields().iter().zip(values) {
            ctx.raw_set(&list, ctx.new_text(name)?, value)?;
        }
        Ok(list)
    }
}

/// Only the next search position changes. The expression's own position
/// may change independently, even before the first step.
#[derive(Clone)]
pub struct Matches {
    run: Run,
    next: (usize, bool),
    shape: Option<Rc<Shape>>,
}

impl Matches {
    pub(in crate::managed::dynamic) fn owners(&self) -> [&Value; 2] { [&self.run.regex, &self.run.text] }

    pub(in crate::managed::dynamic) fn advance(&mut self, ctx: &Context) -> Res<Option<Value>> {
        let mut matcher = self.run.matcher();
        let Some(m) = matcher.following(ctx, &mut self.next)? else { return Ok(None) };
        self.run.result(ctx, m, self.shape.as_ref()).map(Some)
    }

    pub(in crate::managed::dynamic) fn remaining(&mut self, ctx: &Context) -> Res<Vec<Value>> {
        let mut out = Vec::new();
        let mut matcher = self.run.matcher();
        while let Some(m) = matcher.following(ctx, &mut self.next)? {
            ctx.push(&mut out, self.run.result(ctx, m, self.shape.as_ref())?)?;
        }
        Ok(out)
    }
}

pub(super) fn matches(ctx: &Context, regex: &Value, text: &Value) -> Res<Value> {
    let run = prepare(ctx, regex, text, true)?;
    let start = position(regex).map_or(0, |p| p.1);
    let Some(from) = start_of(ctx, &run, Some(start as i64)) else { return new_cursor(ctx, Cursor::Done) };
    let shape = if !keyed_sequences(ctx) && ctx.rules().has(Rules::FIELDS_ARE_KEYS) && !ctx.rules().has(Rules::NIL_REMOVES) {
        Some(Shape::shared_fields(ctx, abi::LIST, run.fields())?)
    } else { None };
    new_cursor(ctx, Cursor::Matches(ctx.boxed(Matches { run, next: (from, false), shape })?))
}

/// The element a start index names, or None when it lies past the end.
fn start_of(ctx: &Context, run: &Run, index: Option<i64>) -> Option<usize> {
    let Some(i) = index else { return Some(0) };
    let len = run.subject.unit(run.subject.len()) as i64;
    let policy = ctx.rules().index();
    let pos = if policy == crate::aot_abi::ONE_BASED {
        if i < 0 { len + i + 1 } else { i - 1 }
    } else if policy == crate::aot_abi::FROM_END && i < 0 {
        len + i
    } else {
        i
    };
    let pos = pos.max(0);
    (pos <= len).then(|| run.subject.element(pos as usize))
}

fn options(ctx: &Context, run: &Run, args: &[Value], start: usize) -> Res<ExecOptions> {
    let mode = match opt_int(ctx, args, 3)? {
        Some(1) => Mode::Match,
        Some(2) => Mode::FullMatch,
        _ => run.default_mode(),
    };
    let end = opt_int(ctx, args, 4)?.and_then(|i| start_of(ctx, run, Some(i)));
    Ok(ExecOptions { start, end, mode, must_advance: false })
}

fn first_match<T>(
    ctx: &Context, run: &Run, index: Option<i64>, args: &[Value], take: impl FnOnce(Places<'_>) -> Res<T>,
) -> Res<Option<T>> {
    let Some(start) = start_of(ctx, run, index) else { return Ok(None) };
    let opts = options(ctx, run, args, start)?;
    let mut matcher = run.matcher();
    matcher.search(ctx, opts)?.map(take).transpose()
}

fn exec(ctx: &Context, args: &[Value]) -> Res<Value> {
    let run = prepare(ctx, &arg(args, 0), &arg(args, 1), true)?;
    Ok(first_match(ctx, &run, opt_int(ctx, args, 2)?, args, |m| run.record(ctx, m))?.unwrap_or(Value::NIL))
}

fn test(ctx: &Context, args: &[Value]) -> Res<Value> {
    let run = prepare(ctx, &arg(args, 0), &arg(args, 1), false)?;
    Ok(Value::bool(first_match(ctx, &run, opt_int(ctx, args, 2)?, args, |_| Ok(()))?.is_some()))
}

/// Exec and test advance the same position. Only exec needs the capture record.
pub(super) fn next_match(ctx: &Context, regex: &Value, text: &Value, test: bool) -> Res<Value> {
    let Some((stateful, last)) = position(regex) else { return ctx.raise(TYPE) };
    let run = prepare(ctx, regex, text, !test)?;
    let start = if stateful { last as i64 } else { 0 };
    let found = first_match(ctx, &run, Some(start), &[], |m| {
        let value = if test { Value::bool(true) } else { run.result(ctx, m, None)? };
        Ok((value, run.subject.unit(m.whole().1)))
    })?;
    if stateful { store_position(regex, found.as_ref().map_or(0, |p| p.1)); }
    Ok(found.map_or(if test { Value::bool(false) } else { Value::NULL }, |p| p.0))
}

pub(super) fn search_index(ctx: &Context, regex: &Value, text: &Value) -> Res<Value> {
    let run = prepare(ctx, regex, text, false)?;
    let at = first_match(ctx, &run, Some(0), &[], |m| Ok(index_out(ctx, run.subject.unit(m.whole().0))))?;
    Ok(at.unwrap_or_else(|| int_out(ctx, -1)))
}

pub(super) fn whole_matches(ctx: &Context, regex: &Value, text: &Value) -> Res<Value> {
    store_position(regex, 0);
    let run = prepare(ctx, regex, text, false)?;
    let mut out = Vec::new();
    run.scan(ctx, 0, usize::MAX, |m| ctx.push(&mut out, run.slice(ctx, Some(m.whole()))?))?;
    if out.is_empty() { Ok(Value::NULL) } else { sequence(ctx, out) }
}

fn match_all(ctx: &Context, args: &[Value]) -> Res<Value> {
    let run = prepare(ctx, &arg(args, 0), &arg(args, 1), true)?;
    let Some(start) = start_of(ctx, &run, opt_int(ctx, args, 2)?) else { return sequence(ctx, Vec::new()) };
    let mut records = Vec::new();
    run.scan(ctx, start, usize::MAX, |m| ctx.push(&mut records, run.record(ctx, m)?))?;
    sequence(ctx, records)
}

// ---- replace and split ------------------------------------------------------------------------

/// A piece of what takes the place of a match.
#[derive(Debug, PartialEq, Eq)]
enum Piece<'t> { Text(&'t [u8]), Before, After, Group(usize) }

/// The pieces of a template for a pattern with `groups` groups and no names, as [`expand`] reads them.
fn pieces(template: &str, groups: usize) -> Vec<Piece<'_>> {
    let bytes = template.as_bytes();
    let digit = |at: usize| bytes.get(at).filter(|b| b.is_ascii_digit()).map(|b| usize::from(b - b'0'));
    let mut out = Vec::new();
    let (mut start, mut i) = (0, 0);
    while i + 1 < bytes.len() {
        let found = if bytes[i] != b'$' { None } else {
            match bytes[i + 1] {
                b'$' => Some((Piece::Text(b"$"), 2)),
                b'&' => Some((Piece::Group(0), 2)),
                b'`' => Some((Piece::Before, 2)),
                b'\'' => Some((Piece::After, 2)),
                _ => digit(i + 1).and_then(|first| match digit(i + 2).map(|second| first * 10 + second) {
                    Some(n) if (1..=groups).contains(&n) => Some((Piece::Group(n), 3)),
                    _ => (1..=groups).contains(&first).then_some((Piece::Group(first), 2)),
                }),
            }
        };
        let Some((piece, used)) = found else { i += 1; continue };
        if start < i { out.push(Piece::Text(&bytes[start..i])); }
        out.push(piece);
        i += used;
        start = i;
    }
    if start < bytes.len() { out.push(Piece::Text(&bytes[start..])); }
    out
}

/// At most `limit` matches replaced by a template or a text, written straight into one buffer: the
/// result and the number of matches. None for a subject or template whose bytes cannot just follow each
/// other, and for named groups.
fn replace_bytes(ctx: &Context, run: &Run, template: &Value, expands: bool, limit: usize) -> Option<Res<[Value; 2]>> {
    let Subject::Bytes(subject) = &run.subject else { return None };
    let with = ctx.text_of(template)?;
    if !run.names.is_empty() || with.mode != subject.mode || with.symbol { return None; }
    // Halves of a surrogate pair may meet, and those start with this byte.
    if with.mode == UTF16 && with.bytes().contains(&0xF4) { return None; }
    let spelled = if expands { Some(with.str().or_else(|| core::str::from_utf8(with.bytes()).ok())?) } else { None };
    let written = (|| -> Res<Option<(Vec<u8>, usize)>> {
        let pieces = match spelled {
            Some(s) => pieces(s, run.groups),
            None => vec![Piece::Text(with.bytes())],
        };
        let bytes = subject.bytes();
        let put = |out: &mut Vec<u8>, more: &[u8]| -> Res<()> {
            reserve(ctx, out, more.len())?;
            out.extend_from_slice(more);
            Ok(())
        };
        let (mut out, mut last) = (Vec::new(), 0usize);
        let count = run.scan(ctx, 0, limit, |found| {
            let (start, end) = found.whole();
            put(&mut out, &bytes[last..start])?;
            for piece in &pieces {
                match piece {
                    Piece::Text(t) => put(&mut out, t)?,
                    Piece::Before => put(&mut out, &bytes[..start])?,
                    Piece::After => put(&mut out, &bytes[end..])?,
                    Piece::Group(n) => if let Some((a, b)) = found.get(*n) { put(&mut out, &bytes[a..b])?; },
                }
            }
            if out.len() > ctx.text_budget() { return ctx.oversized("string length"); }
            last = end;
            Ok(())
        })?;
        if count == 0 { return Ok(None); }
        put(&mut out, &bytes[last..])?;
        Ok(Some((out, count)))
    })();
    Some(match written {
        Err(status) => Err(status),
        Ok(None) => Ok([run.text.clone(), int_out(ctx, 0)]),
        Ok(Some((out, _))) if out.len() > ctx.text_budget() => ctx.oversized("string length"),
        Ok(Some((out, count))) => super::super::text::cut(ctx, subject.mode, &out).map(|text| [text, int_out(ctx, count as i64)]),
    })
}

fn replace(ctx: &Context, args: &[Value]) -> Res<Value> {
    let run = prepare(ctx, &arg(args, 0), &arg(args, 1), true)?;
    let flags = opt_int(ctx, args, 3)?.unwrap_or(0) as u32;
    let limit = if flags & abi::REGEX_ALL == 0 {
        1
    } else {
        opt_int(ctx, args, 4)?.filter(|n| *n > 0).map_or(usize::MAX, |n| n as usize)
    };
    let replacement = arg(args, 2);
    let callback = ctx.is_callable(&replacement).then(|| replacement.clone());
    let template = if callback.is_none() { Some(text_value(ctx, &replacement)?) } else { None };
    if let Some(t) = &template {
        if let Some(done) = replace_bytes(ctx, &run, t, flags & abi::REGEX_TEMPLATE != 0, limit) { return give_all(ctx, done?); }
    }
    let literal = match &template {
        Some(t) if flags & abi::REGEX_TEMPLATE != 0 => {
            let Some(text) = ctx.text_of(t) else { return ctx.raise(TYPE) };
            let Some(s) = text.str().or_else(|| core::str::from_utf8(text.bytes()).ok()) else { return ctx.raise(ENCODING) };
            Some(String::from(s))
        }
        _ => None,
    };
    // Finish matching before any replacement callback can run. Keep only the engine's
    // packed offsets, including the unset marker for groups that did not participate.
    let mut found = Vec::new();
    let count = run.scan(ctx, 0, limit, |m| {
        reserve(ctx, &mut found, m.numbers().len())?;
        found.extend_from_slice(m.numbers());
        Ok(())
    })?;
    if found.is_empty() { return give_all(ctx, [run.text.clone(), int_out(ctx, 0)]); }
    let total = ctx.text_units(&run.text);
    let mut pieces = Vec::new();
    let mut last = 0usize;
    for numbers in found.chunks_exact(2 * (run.groups + 1)) {
        let m = Places::of(numbers);
        let (from, to) = run.units(m.whole());
        ctx.push(&mut pieces, ctx.text_slice(&run.text, last, from)?)?;
        let texts = run.captures(ctx, m)?;
        let groups = run.named(ctx, &texts)?;
        if let Some(f) = &callback {
            let mut call = Vec::new();
            reserve(ctx, &mut call, texts.len() + 3)?;
            let (index, whole) = (index_out(ctx, from), run.text.clone());
            if flags & abi::REGEX_LIST_ARGUMENTS != 0 {
                call.extend([sequence(ctx, texts)?, index, whole, groups]);
            } else {
                call.extend(texts);
                call.extend([index, whole]);
                if !groups.is_nil() { call.push(groups); }
            }
            let result = call_with(ctx, f, &call)?;
            ctx.push(&mut pieces, text_value(ctx, &result)?)?;
        } else if let Some(s) = &literal {
            expand(ctx, &run, s, &texts, &groups, (from, to), total, &mut pieces)?;
        } else if let Some(t) = &template {
            ctx.push(&mut pieces, t.clone())?;
        }
        last = to;
    }
    ctx.push(&mut pieces, ctx.text_slice(&run.text, last, total)?)?;
    let count = int_out(ctx, count as i64);
    give_all(ctx, [ctx.concat(&pieces)?, count])
}

/// The pieces of a template: `$$`, `$&`, `` $` ``, `$'`, `$n`, `$nn` and `$<name>`.
fn expand(
    ctx: &Context, run: &Run, template: &str, texts: &[Value], groups: &Value, span: (usize, usize), total: usize,
    out: &mut Vec<Value>,
) -> Res<()> {
    let bytes = template.as_bytes();
    let (mut run_start, mut i) = (0, 0);
    while i < bytes.len() {
        if bytes[i] != b'$' || i + 1 >= bytes.len() {
            i += 1;
            continue;
        }
        let digit = |at: usize| bytes.get(at).filter(|b| b.is_ascii_digit()).map(|b| usize::from(b - b'0'));
        let (piece, used): (Option<Value>, usize) = match bytes[i + 1] {
            b'$' => (Some(ctx.new_text("$")?), 2),
            b'&' => (texts.first().cloned(), 2),
            b'`' => (Some(ctx.text_slice(&run.text, 0, span.0)?), 2),
            b'\'' => (Some(ctx.text_slice(&run.text, span.1, total)?), 2),
            b'0'..=b'9' => {
                let first = digit(i + 1).unwrap_or(0);
                let groups_held = texts.len().saturating_sub(1);
                match digit(i + 2).map(|second| first * 10 + second) {
                    Some(n) if (1..=groups_held).contains(&n) => (texts.get(n).cloned(), 3),
                    _ if (1..=groups_held).contains(&first) => (texts.get(first).cloned(), 2),
                    _ => {
                        i += 1;
                        continue;
                    }
                }
            }
            b'<' if !groups.is_nil() => match template[i + 2..].find('>') {
                Some(close) => {
                    let key = ctx.new_spelled(&template[i + 2..i + 2 + close])?;
                    (ctx.raw_get(groups, &key)?, close + 3)
                }
                None => {
                    i += 1;
                    continue;
                }
            },
            _ => {
                i += 1;
                continue;
            }
        };
        if run_start < i { ctx.push(out, ctx.new_spelled(&template[run_start..i])?)?; }
        if let Some(p) = piece.filter(|p| !p.is_nil()) { ctx.push(out, p)?; }
        i += used;
        run_start = i;
    }
    if run_start < bytes.len() { ctx.push(out, ctx.new_spelled(&template[run_start..])?)?; }
    Ok(())
}

fn split(ctx: &Context, args: &[Value]) -> Res<Value> {
    let run = prepare(ctx, &arg(args, 0), &arg(args, 1), false)?;
    let flags = opt_int(ctx, args, 3)?.unwrap_or(0) as u32;
    let limit = opt_int(ctx, args, 2)?;
    let mut out = Vec::new();
    if flags & abi::REGEX_EVERY_MATCH != 0 {
        let splits = limit.filter(|n| *n > 0).map_or(usize::MAX, |n| n as usize);
        let mut last = 0usize;
        run.scan(ctx, 0, splits, |m| {
            let (start, end) = m.whole();
            ctx.push(&mut out, run.slice(ctx, Some((last, start)))?)?;
            for group in 1..=m.groups() { ctx.push(&mut out, run.slice(ctx, m.get(group))?)?; }
            last = end;
            Ok(())
        })?;
        ctx.push(&mut out, run.slice(ctx, Some((last, run.subject.len())))?)?;
        return sequence(ctx, out);
    }
    let wanted = limit.map_or(usize::MAX, |n| n as u32 as usize);
    if wanted == 0 { return sequence(ctx, out); }
    let n = run.subject.len();
    let mut matcher = run.matcher();
    if n == 0 {
        let probe = ExecOptions { start: 0, end: None, mode: Mode::Match, must_advance: false };
        if matcher.search(ctx, probe)?.is_none() { ctx.push(&mut out, run.text.clone())?; }
        return sequence(ctx, out);
    }
    let (mut piece_start, mut at) = (0usize, 0usize);
    while at < n {
        let opts = ExecOptions { start: at, end: None, mode: Mode::Search, must_advance: false };
        let Some(found) = matcher.search(ctx, opts)? else { break };
        let (start, end) = found.whole();
        if start >= n { break; }
        if end == piece_start {
            at = start + 1;
            continue;
        }
        ctx.push(&mut out, run.slice(ctx, Some((piece_start, start)))?)?;
        if out.len() == wanted { return sequence(ctx, out); }
        for group in 1..=found.groups() {
            ctx.push(&mut out, run.slice(ctx, found.get(group))?)?;
            if out.len() == wanted { return sequence(ctx, out); }
        }
        piece_start = end;
        at = end;
    }
    ctx.push(&mut out, run.slice(ctx, Some((piece_start, n)))?)?;
    sequence(ctx, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;

    fn rules() -> Rules {
        Rules::new(crate::aot_abi::ZERO_BASED, UTF16, abi::NumberFormat::Shortest)
            .with(Rules::TEXT_KEYS).with(Rules::FIELDS_ARE_KEYS).with(Rules::DOUBLE_NUMBERS)
    }

    #[test]
    fn tests_and_exec_share_a_position_but_search_does_not_move_it() {
        use Intrinsic as I;
        with_names(rules(), &[], |ctx| {
            let text = |s: &str| ctx.new_text(s).unwrap();
            let re = compile(ctx, &[text("(?<letter>a)(b)?"), text("dgu")]).unwrap();
            let input = text("\u{1f600}aba");
            let probe = || ctx.intrinsic(I::PatternTest, vec![re.clone(), input.clone()]).unwrap().as_bool().unwrap();
            assert!(probe());
            assert_eq!(position(&re), Some((true, 4)));
            let at = ctx.intrinsic(I::PatternSearch, vec![input.clone(), re.clone()]).unwrap();
            assert_eq!(at.as_index(), Some(2));
            assert_eq!(position(&re), Some((true, 4)));
            let next = ctx.intrinsic(I::PatternExec, vec![re.clone(), input.clone()]).unwrap();
            let parts = snapshot(ctx, &next).unwrap();
            assert_eq!(parts.len(), 3);
            assert!(ctx.identical(&parts[1], &text("a")) && parts[2].is_nil());
            let spans = ctx.raw_get(&next, &text("indices")).unwrap().unwrap();
            let groups = ctx.raw_get(&spans, &text("groups")).unwrap().unwrap();
            let letter = ctx.raw_get(&groups, &text("letter")).unwrap().unwrap();
            let bounds = snapshot(ctx, &letter).unwrap();
            assert_eq!(bounds.iter().map(Value::as_index).collect::<Vec<_>>(), [Some(4), Some(5)]);
            assert_eq!(position(&re), Some((true, 5)));
            assert!(!probe());
            assert_eq!(position(&re), Some((true, 0)));
            let sticky = compile(ctx, &[text("b"), text("y")]).unwrap();
            store_position(&sticky, 9);
            assert_eq!(next_match(ctx, &sticky, &input, true).unwrap().as_bool(), Some(false));
            assert_eq!(position(&sticky), Some((true, 0)));
            assert_eq!(next_match(ctx, &sticky, &input, true).unwrap().as_bool(), Some(false));
            store_position(&sticky, 3);
            assert_eq!(next_match(ctx, &sticky, &input, true).unwrap().as_bool(), Some(true));
            assert_eq!(position(&sticky), Some((true, 4)));
        });
    }

    #[test]
    fn match_cursor_only_allocates_results_as_requested() {
        with_names(rules(), &[], |ctx| {
            let text = |s: &str| ctx.new_text(s).unwrap();
            let re = compile(ctx, &[text("a"), text("g")]).unwrap();
            let input = text("aaaa");
            store_position(&re, 1);
            let live = ctx.heap.live_objects();
            let it = matches(ctx, &re, &input).unwrap();
            assert_eq!(ctx.heap.live_objects(), live + 1);
            store_position(&re, 0);
            let first = ctx.advance(&it).unwrap().unwrap();
            assert_eq!(ctx.raw_get(&first, &text("index")).unwrap().unwrap().as_index(), Some(1));
            assert!(ctx.raw_get(&first, &text("groups")).unwrap().unwrap().is_nil());
            assert_eq!(ctx.collect(&it).unwrap().len(), 2);
            assert!(ctx.advance(&it).unwrap().is_none());
            assert_eq!(position(&re), Some((true, 0)));
            ctx.raw_set(&first, text("extra"), Value::int(42)).unwrap();
            assert!(ctx.identical(&ctx.raw_get(&first, &text("input")).unwrap().unwrap(), &input));
        });
    }

    #[test]
    fn whole_matches_keep_empty_matches_and_split_keeps_only_subgroups() {
        use Intrinsic as I;
        with_names(rules(), &[], |ctx| {
            let text = |s: &str| ctx.new_text(s).unwrap();
            let matches = |s: &str, pattern: &str| {
                let re = compile(ctx, &[text(pattern), text("gu")]).unwrap();
                ctx.intrinsic(I::PatternMatch, vec![text(s), re]).unwrap()
            };
            let shown = |list: &Value| snapshot(ctx, list).unwrap().iter()
                .map(|v| ctx.display(v, false).unwrap()).collect::<Vec<_>>();
            assert_eq!(shown(&matches("abac", "(a)(b)?")), ["ab", "a"]);
            assert_eq!(shown(&matches("\u{1f600}", "()")), ["", ""]);
            assert_eq!(matches("x", "z").tag(), abi::NULL);
            let re = compile(ctx, &[text("(,)|(;)")]).unwrap();
            let input = text("a,b;c");
            let pieces = split(ctx, &[re.clone(), input.clone(), Value::int(4)]).unwrap();
            let parts = snapshot(ctx, &pieces).unwrap();
            assert_eq!(parts.len(), 4);
            assert!(ctx.identical(&parts[0], &text("a")) && ctx.identical(&parts[1], &text(",")));
            assert!(parts[2].is_nil() && ctx.identical(&parts[3], &text("b")));
            let every = Value::int(i64::from(abi::REGEX_EVERY_MATCH));
            let pieces = split(ctx, &[re, input, Value::int(1), every]).unwrap();
            let parts = snapshot(ctx, &pieces).unwrap();
            assert_eq!(parts.len(), 4);
            assert!(parts[2].is_nil() && ctx.identical(&parts[3], &text("b;c")));
        });
    }

    #[test]
    fn a_template_falls_into_the_pieces_its_groups_allow() {
        use Piece::*;
        assert_eq!(pieces("$2-$1", 2), [Group(2), Text(b"-"), Group(1)]);
        assert_eq!(pieces("a$$b$&$`$'", 0), [Text(b"a"), Text(b"$"), Text(b"b"), Group(0), Before, After]);
        assert_eq!(pieces("$12$01$10", 1), [Group(1), Text(b"2"), Group(1), Group(1), Text(b"0")]);
        assert_eq!(pieces("$0$3$<x>$", 2), [Text(b"$0$3$<x>$")]);
        assert_eq!(pieces("$12", 12), [Group(12)]);
        assert!(pieces("", 1).is_empty());
    }

    #[test]
    fn replacing_in_bytes_gives_what_the_general_way_gives() {
        with_names(rules(), &[], |ctx| {
            let text = |s: &str| ctx.new_text(s).unwrap();
            let run = |pattern: &str, on: &str, with: &str, flags: u32| {
                let regex = compile(ctx, &[text(pattern), text("g")]).unwrap();
                let done = replace(ctx, &[regex, text(on), text(with), Value::int(i64::from(flags))]).unwrap();
                ctx.display(&done, false).unwrap()
            };
            let all = abi::REGEX_ALL | abi::REGEX_TEMPLATE;
            assert_eq!(run(r"n(\d+) (\d+)", "n1 2, n30 4!", "$2-$1", all), "2-1, 4-30!");
            assert_eq!(run(r"n(\d+) (\d+)", "n1 2, n30 4!", "$2-$1", abi::REGEX_TEMPLATE), "2-1, n30 4!");
            assert_eq!(run(r"(a)|b", "ab", "[$1]", all), "[a][]");
            assert_eq!(run("", "ab", "\u{e9}", all), "\u{e9}a\u{e9}b\u{e9}");
            assert_eq!(run("x", "abc", "$&", all), "abc");
            assert_eq!(run("b", "abc", "$`$'", all), "aacc");
            assert_eq!(run("b", "abc", "$&", abi::REGEX_ALL), "a$&c");
            // Wide subjects and named groups take the general way.
            assert_eq!(run("(b)", "\u{e9}b", "$1$1", all), "\u{e9}bb");
            assert_eq!(run("(?<x>b)", "ab", "$<x>$<x>", all), "abb");
            assert_eq!(run("(a)(b)?(c)?(d)?", "\u{e9}abcd a", "$4-$2", all), "\u{e9}d-b -");
        });
    }
}
