//! Regular expressions, over the shared engine of `lumen_common::regex` (ids 464..=479).
//!
//! Positions are text units of the module: UTF-16 units, code points or bytes. The matcher sees
//! UTF-16 text as units, or as code points when the expression has the `u` or `v` flag.
use super::*;
use alloc::vec;
use lumen_common::regex::{js, sre, BacktrackLimit, Captures, Dialect, ExecOptions, Mode, Regex as Program, Runner};
use lumen_common::smuggle;

/// The native payload of a regular expression value.
pub(in crate::managed) struct Compiled {
    program: Program,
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

pub(super) fn store_position(v: &Value, at: usize) -> bool {
    with(v, |c| c.last.set(at)).is_some()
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

    fn exec(&self, program: &Program, opts: ExecOptions) -> Result<Option<Captures>, BacktrackLimit> {
        match self {
            Self::Bytes(t) => program.exec(t.bytes(), opts),
            Self::Wide { elems, .. } => program.exec(&elems[..], opts),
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
        program, source, flags: ctx.new_text(&flags.canonical)?,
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
        program, source: ctx.new_text("")?, flags: ctx.new_text("")?,
        unicode: false, sticky: false, indices: true, global: false, last: core::cell::Cell::new(0),
    };
    ctx.object(Object::Regex(ctx.boxed(compiled)?))
}

// ---- matching ---------------------------------------------------------------------------------

/// A regular expression applied to one text.
struct Run {
    regex: Value,
    text: Value,
    subject: Subject,
    names: Vec<(String, usize)>,
    sticky: bool,
    indices: bool,
    /// An empty match does not move the next search on: it only may not be empty there again.
    retries_empty: bool,
}

fn prepare(ctx: &Context, regex: &Value, text: &Value) -> Res<Run> {
    let shape = with(regex, |c| {
        (c.unicode, c.sticky, c.indices, c.program.options().dialect == Dialect::Python, c.program.names.clone())
    });
    let Some((unicode, sticky, indices, retries_empty, names)) = shape else { return ctx.raise(TYPE) };
    let text = text_value(ctx, text)?;
    let Some(t) = ctx.text_of(&text) else { return ctx.raise(TYPE) };
    let subject = Subject::new(ctx, &t, unicode)?;
    Ok(Run { regex: regex.clone(), text, subject, names, sticky, indices, retries_empty })
}

impl Run {
    fn search(&self, ctx: &Context, opts: ExecOptions) -> Res<Option<Captures>> {
        match with(&self.regex, |c| self.subject.exec(&c.program, opts)) {
            Some(Ok(found)) => Ok(found),
            Some(Err(BacktrackLimit)) => ctx.raise(abi::STACK_LIMIT),
            None => ctx.raise(TYPE),
        }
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
    fn scan(&self, ctx: &Context, from: usize, limit: usize) -> Res<Vec<Captures>> {
        let mut out = Vec::new();
        let (mut from, mut must_advance) = (from, false);
        let n = self.subject.len();
        while out.len() < limit && from <= n {
            let opts = ExecOptions { start: from, end: None, mode: self.default_mode(), must_advance };
            let Some(found) = self.search(ctx, opts)? else { break };
            let Some((start, end)) = found[0] else { break };
            (from, must_advance) = self.after((start, end));
            ctx.push(&mut out, found)?;
        }
        Ok(out)
    }

    fn captures(&self, ctx: &Context, found: &Captures) -> Res<Vec<Value>> {
        let mut texts = Vec::new();
        reserve(ctx, &mut texts, found.len())?;
        for span in found.iter() { texts.push(self.slice(ctx, *span)?); }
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

    /// `[captures, index, end, groups, spans]`.
    fn record(&self, ctx: &Context, found: &Captures) -> Res<Value> {
        let texts = self.captures(ctx, found)?;
        let groups = self.named(ctx, &texts)?;
        let (index, end) = match found[0] {
            Some(span) => {
                let (from, to) = self.units(span);
                (index_out(ctx, from), int_out(ctx, to as i64))
            }
            None => (Value::NIL, Value::NIL),
        };
        let spans = if self.indices {
            let mut pairs = Vec::new();
            reserve(ctx, &mut pairs, found.len())?;
            for span in found.iter() {
                pairs.push(match *span {
                    Some(s) => {
                        let (from, to) = self.units(s);
                        sequence(ctx, vec![index_out(ctx, from), int_out(ctx, to as i64)])?
                    }
                    None => Value::NIL,
                });
            }
            let list = sequence(ctx, pairs.clone())?;
            if !self.names.is_empty() {
                let by_name = record(ctx)?;
                for (name, group) in &self.names {
                    let key = ctx.new_text(name)?;
                    if ctx.raw_get(&by_name, &key)?.is_some_and(|v| !v.is_nil()) { continue; }
                    ctx.raw_set(&by_name, key, pairs.get(*group).cloned().unwrap_or(Value::NIL))?;
                }
                ctx.raw_set(&list, ctx.new_text("groups")?, by_name)?;
            }
            list
        } else {
            Value::NIL
        };
        sequence(ctx, vec![sequence(ctx, texts)?, index, end, groups, spans])
    }
}

/// The element a start index names, or None when it lies past the end.
fn start_of(ctx: &Context, run: &Run, index: Option<i64>) -> Option<usize> {
    let Some(i) = index else { return Some(0) };
    let len = ctx.text_units(&run.text) as i64;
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

fn first_match(ctx: &Context, args: &[Value]) -> Res<(Run, Option<Captures>)> {
    let run = prepare(ctx, &arg(args, 0), &arg(args, 1))?;
    let Some(start) = start_of(ctx, &run, opt_int(ctx, args, 2)?) else { return Ok((run, None)) };
    let opts = options(ctx, &run, args, start)?;
    let found = run.search(ctx, opts)?;
    Ok((run, found))
}

fn exec(ctx: &Context, args: &[Value]) -> Res<Value> {
    match first_match(ctx, args)? {
        (run, Some(found)) => run.record(ctx, &found),
        (_, None) => Ok(Value::NIL),
    }
}

fn test(ctx: &Context, args: &[Value]) -> Res<Value> {
    Ok(Value::bool(first_match(ctx, args)?.1.is_some()))
}

fn match_all(ctx: &Context, args: &[Value]) -> Res<Value> {
    let run = prepare(ctx, &arg(args, 0), &arg(args, 1))?;
    let Some(start) = start_of(ctx, &run, opt_int(ctx, args, 2)?) else { return sequence(ctx, Vec::new()) };
    let mut records = Vec::new();
    for found in run.scan(ctx, start, usize::MAX)? {
        let record = run.record(ctx, &found)?;
        ctx.push(&mut records, record)?;
    }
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
    let written = self::with(&run.regex, |c| -> Res<Option<(Vec<u8>, usize)>> {
        let pieces = match spelled {
            Some(s) => pieces(s, c.program.ngroups),
            None => vec![Piece::Text(with.bytes())],
        };
        let bytes = subject.bytes();
        let put = |out: &mut Vec<u8>, more: &[u8]| -> Res<()> {
            reserve(ctx, out, more.len())?;
            out.extend_from_slice(more);
            Ok(())
        };
        let mut runner = Runner::default();
        let (mut out, mut count, mut last) = (Vec::new(), 0usize, 0usize);
        let (mut from, mut must_advance) = (0, false);
        while count < limit && from <= bytes.len() {
            let opts = ExecOptions { start: from, end: None, mode: run.default_mode(), must_advance };
            let found = match runner.exec(&c.program, bytes, &opts) {
                Ok(Some(found)) => found,
                Ok(None) => break,
                Err(BacktrackLimit) => return ctx.raise(abi::STACK_LIMIT),
            };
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
            (last, count) = (end, count + 1);
            (from, must_advance) = run.after((start, end));
        }
        if count == 0 { return Ok(None); }
        put(&mut out, &bytes[last..])?;
        Ok(Some((out, count)))
    })?;
    Some(match written {
        Err(status) => Err(status),
        Ok(None) => Ok([run.text.clone(), int_out(ctx, 0)]),
        Ok(Some((out, _))) if out.len() > ctx.text_budget() => ctx.oversized("string length"),
        Ok(Some((out, count))) => super::super::text::cut(ctx, subject.mode, &out).map(|text| [text, int_out(ctx, count as i64)]),
    })
}

fn replace(ctx: &Context, args: &[Value]) -> Res<Value> {
    let run = prepare(ctx, &arg(args, 0), &arg(args, 1))?;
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
    let found = run.scan(ctx, 0, limit)?;
    if found.is_empty() { return give_all(ctx, [run.text.clone(), int_out(ctx, 0)]); }
    let total = ctx.text_units(&run.text);
    let mut pieces = Vec::new();
    let mut last = 0usize;
    for m in &found {
        let Some(span) = m[0] else { continue };
        let (from, to) = run.units(span);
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
    let count = int_out(ctx, found.len() as i64);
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
    let run = prepare(ctx, &arg(args, 0), &arg(args, 1))?;
    let flags = opt_int(ctx, args, 3)?.unwrap_or(0) as u32;
    let total = ctx.text_units(&run.text);
    let limit = opt_int(ctx, args, 2)?;
    let mut out = Vec::new();
    if flags & abi::REGEX_EVERY_MATCH != 0 {
        let splits = limit.filter(|n| *n > 0).map_or(usize::MAX, |n| n as usize);
        let mut last = 0usize;
        for m in &run.scan(ctx, 0, splits)? {
            let Some(span) = m[0] else { continue };
            let (from, to) = run.units(span);
            ctx.push(&mut out, ctx.text_slice(&run.text, last, from)?)?;
            for group in run.captures(ctx, m)?.into_iter().skip(1) { ctx.push(&mut out, group)?; }
            last = to;
        }
        ctx.push(&mut out, ctx.text_slice(&run.text, last, total)?)?;
        return sequence(ctx, out);
    }
    let wanted = limit.map_or(usize::MAX, |n| n as u32 as usize);
    if wanted == 0 { return sequence(ctx, out); }
    let n = run.subject.len();
    if n == 0 {
        let probe = ExecOptions { start: 0, end: None, mode: Mode::Match, must_advance: false };
        if run.search(ctx, probe)?.is_none() { ctx.push(&mut out, run.text.clone())?; }
        return sequence(ctx, out);
    }
    let (mut piece_start, mut at) = (0usize, 0usize);
    while at < n {
        let opts = ExecOptions { start: at, end: None, mode: Mode::Search, must_advance: false };
        let Some(found) = run.search(ctx, opts)? else { break };
        let Some((start, end)) = found[0] else { break };
        if start >= n { break; }
        if end == piece_start {
            at = start + 1;
            continue;
        }
        let (from, _) = run.units((piece_start, start));
        ctx.push(&mut out, ctx.text_slice(&run.text, from, run.subject.unit(start))?)?;
        if out.len() == wanted { return sequence(ctx, out); }
        for group in run.captures(ctx, &found)?.into_iter().skip(1) {
            ctx.push(&mut out, group)?;
            if out.len() == wanted { return sequence(ctx, out); }
        }
        piece_start = end;
        at = end;
    }
    ctx.push(&mut out, ctx.text_slice(&run.text, run.subject.unit(piece_start), total)?)?;
    sequence(ctx, out)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, UTF16, abi::NumberFormat::Shortest)
            .with(Rules::TEXT_KEYS).with(Rules::FIELDS_ARE_KEYS).with(Rules::DOUBLE_NUMBERS);
        crate::managed::dynamic::image::tests::with_names(rules, &[], |ctx| {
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
        });
    }
}
