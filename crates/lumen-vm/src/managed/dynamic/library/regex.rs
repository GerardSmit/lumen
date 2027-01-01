//! Regular expressions, over the shared engine of `lumen_common::regex` (ids 464..=479).
//!
//! Positions are text units of the module: UTF-16 units, code points or bytes. The matcher sees
//! UTF-16 text as units, or as code points when the expression has the `u` or `v` flag.
use super::*;
use alloc::borrow::Cow;
use alloc::rc::Rc;
use alloc::vec;
use core::cell::OnceCell;
use crate::string::index::{CodePoints, PosIndex, Utf16};
use super::super::table::{Cursor, Shape};
use lumen_common::regex::{js, sre, literal_source, BacktrackLimit, Dialect, ExecOptions, Mode, Places, Regex as Program, Runner};
use lumen_common::smuggle;

#[cfg(target_pointer_width = "64")]
mod literals;
#[cfg(target_pointer_width = "64")]
pub(in crate::managed::dynamic) use literals::Literals;

/// The immutable part of an expression. The canonical flags are plain text.
struct Pattern {
    program: Program,
    flags: Value,
    unicode: bool,
    sticky: bool,
    indices: bool,
    global: bool,
}

/// Every evaluation makes a fresh object, including its position.
pub(in crate::managed) struct Compiled {
    pattern: Rc<Pattern>,
    source: Value,
    last: core::cell::Cell<usize>,
}

impl Compiled {
    pub(in crate::managed) fn edges(&self) -> impl Iterator<Item = &Value> {
        [&self.source, &self.pattern.flags].into_iter()
    }
}

/// Module literals and inline texts have stable words. Never remember
/// the address of a transient buffer, or skip a conversion by the program.
fn literal_word(ctx: &Context, value: &Value) -> Option<Word> {
    let word = value.word();
    (word.tag == abi::SHORT || word.tag == abi::TEXT && word.aux & abi::TEXT_SYMBOL == 0 && ctx.name_hint(value).is_some())
        .then_some(word)
}

const KEPT: usize = 8;
type PatternKey = (Word, Word, u32);

#[derive(Default)]
pub(in crate::managed::dynamic) struct Programs {
    recent: core::cell::RefCell<Vec<(PatternKey, Rc<Pattern>)>>,
    #[cfg(target_pointer_width = "64")]
    pub literals: Literals,
    // At most one idle scratch buffer, even after many different expressions.
    runner: core::cell::Cell<Runner>,
    /// What the lists of captures have in common, without and with their positions.
    results: [OnceCell<Rc<Shape>>; 2],
}

impl Programs {
    fn keep(&self, key: PatternKey, pattern: &Rc<Pattern>) {
        let mut recent = self.recent.borrow_mut();
        if recent.len() == KEPT { recent.remove(0); }
        if recent.try_reserve(1).is_ok() { recent.push((key, pattern.clone())); }
    }
}

#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg_attr(feature = "aot-specialize", inline(always))]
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
        I::RegexSource => {
            let source = parts(ctx, args, |c| c.source.clone())?;
            match ctx.text_of(&source).as_ref().and_then(|t| t.str()).map(literal_source) {
                Some(Cow::Owned(shown)) => ctx.new_spelled(&shown),
                _ => Ok(source),
            }
        }
        I::RegexFlags => parts(ctx, args, |c| c.pattern.flags.clone()),
        _ => ctx.raise(UNSUPPORTED),
    }
}

/// The literal form of an expression: `/source/flags`.
pub(in crate::managed::dynamic) fn literal(ctx: &Context, v: &Value) -> Option<Vec<u8>> {
    with(v, |c| {
        let mut out = alloc::vec![b'/'];
        let source = ctx.text_of(&c.source)?;
        match source.str().map(literal_source) {
            Some(shown) => out.extend_from_slice(shown.as_bytes()),
            None => out.extend_from_slice(source.bytes()),
        }
        out.push(b'/');
        out.extend_from_slice(ctx.text_of(&c.pattern.flags)?.bytes());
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
    with(v, |c| (c.pattern.global || c.pattern.sticky, c.last.get()))
}

pub(super) fn global(v: &Value) -> bool { with(v, |c| c.pattern.global).unwrap_or(false) }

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
    Units(Text, Vec<u16>),
    Points(Text, smuggle::Utf16Points),
    Characters(Text, Vec<u32>),
}

impl Subject {
    fn new(ctx: &Context, text: &Text, unicode: bool) -> Res<Self> {
        if text.mode == BYTES || text.ascii() { return Ok(Self::Bytes(text.clone())); }
        let Some(s) = text.str() else { return ctx.raise(ENCODING) };
        if text.mode == UTF16 {
            let units = ctx.try_storage(|| smuggle::try_utf16_units(s))?;
            if unicode {
                if let Some(points) = ctx.try_storage(|| smuggle::Utf16Points::try_new(&units))? {
                    return Ok(Self::Points(text.clone(), points));
                }
            }
            return Ok(Self::Units(text.clone(), units));
        }
        let mut elems = Vec::new();
        reserve(ctx, &mut elems, text.bytes().len())?;
        elems.extend(smuggle::code_points(s));
        Ok(Self::Characters(text.clone(), elems))
    }

    fn original(&self) -> &Text {
        match self {
            Self::Bytes(t) | Self::Units(t, _) | Self::Points(t, _) | Self::Characters(t, _) => t,
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Bytes(t) => t.bytes().len(),
            Self::Units(_, units) => units.len(),
            Self::Points(_, points) => points.elements().len(),
            Self::Characters(_, elems) => elems.len(),
        }
    }

    /// The text unit at which element `e` begins.
    fn unit(&self, e: usize) -> usize {
        match self {
            Self::Points(_, points) => points.unit_of(e),
            _ => e,
        }
    }

    /// The element containing text unit `u`, or the end.
    fn element(&self, u: usize) -> usize {
        match self {
            Self::Points(_, points) => points.element_of(u),
            _ => u.min(self.len()),
        }
    }

    /// The characters of a pattern read from this subject.
    fn characters(&self) -> Vec<char> {
        match self {
            Self::Bytes(t) => t.bytes().iter().map(|&b| char::from(b)).collect(),
            Self::Units(_, units) => units.iter().map(|&c| js::elem_of_cp(u32::from(c))).collect(),
            Self::Points(_, points) => points.elements().iter().copied().map(js::elem_of_cp).collect(),
            Self::Characters(_, elems) => elems.iter().copied().map(js::elem_of_cp).collect(),
        }
    }
}

// ---- compilation ------------------------------------------------------------------------------

fn compile(ctx: &Context, args: &[Value]) -> Res<Value> {
    let given = arg(args, 0);
    let copied = with(&given, |c| (c.source.clone(), c.pattern.flags.clone()));
    let (source, inherited) = match copied {
        Some((s, f)) => (s, Some(f)),
        None => (text_value(ctx, &given)?, None),
    };
    let flags = opt(args, 1).or(inherited.as_ref());
    let cache = &ctx.state().patterns;
    #[cfg(target_pointer_width = "64")]
    let literal = flags.and_then(|flags| cache.literals.find([ctx.name_hint(&source)?.0, ctx.name_hint(flags)?.0]));
    #[cfg(target_pointer_width = "64")]
    if let Some((literal, pattern)) = literal.and_then(|l| Some((l, l.made.get()?))) {
        let new = instance(ctx, source, pattern.clone())?;
        literal.keep(&new);
        return Ok(new);
    }
    let key = literal_word(ctx, &source).and_then(|s| {
        let f = match flags { Some(v) => literal_word(ctx, v)?, None => Word::NIL };
        Some((s, f, ctx.rules().units()))
    });
    if let Some(key) = key {
        let hit = cache.recent.borrow().iter().rev().find(|(k, _)| *k == key).map(|(_, p)| p.clone());
        if let Some(pattern) = hit { return instance(ctx, source, pattern); }
    }
    let flag_text = match flags {
        Some(v) => ctx.display(v, false)?,
        None => String::new(),
    };
    let Ok(flags) = js::Flags::parse(&flag_text) else { return ctx.raise(abi::MALFORMED) };
    let Some(text) = ctx.text_of(&source) else { return ctx.raise(TYPE) };
    let pattern = Subject::new(ctx, &text, flags.unicode)?.characters();
    let Ok(program) = js::compile(pattern, &flags) else { return ctx.raise(abi::MALFORMED) };
    #[cfg(target_pointer_width = "64")]
    let program = match literal { Some(l) => l.with_code(program), None => program };
    let pattern = Rc::new(Pattern {
        program, flags: ctx.new_text(&flags.canonical)?,
        unicode: flags.unicode, sticky: flags.sticky, indices: flags.has_indices,
        global: flags.global,
    });
    #[cfg(target_pointer_width = "64")]
    if let Some(literal) = literal {
        if pattern.program.fits_instructions(1 << 12) { let _ = literal.made.set(pattern.clone()); }
        return instance(ctx, source, pattern);
    }
    if let Some(key) = key {
        if text.bytes().len() <= 256 && pattern.program.fits_instructions(256) { cache.keep(key, &pattern); }
    }
    instance(ctx, source, pattern)
}

/// An expression of these constants that the program made and has no more, as good as new.
#[cfg(target_pointer_width = "64")]
pub(super) fn made_again(ctx: &Context, source: &Value, flags: &Value) -> Option<Value> {
    let constants = [ctx.name_hint(source)?.0, ctx.name_hint(flags)?.0];
    let old = ctx.state().patterns.literals.find(constants)?.unused()?;
    store_position(&old, 0);
    Some(old)
}

fn instance(ctx: &Context, source: Value, pattern: Rc<Pattern>) -> Res<Value> {
    let compiled = Compiled { pattern, source, last: core::cell::Cell::new(0) };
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
    let pattern = Rc::new(Pattern {
        program, flags: ctx.new_text("")?,
        unicode: false, sticky: false, indices: true, global: false,
    });
    instance(ctx, ctx.new_text("")?, pattern)
}

// ---- matching ---------------------------------------------------------------------------------

#[derive(Clone)]
enum Positions {
    Units(PosIndex<Utf16>),
    Characters(PosIndex<CodePoints>),
}

/// A regular expression applied to one text.
#[derive(Clone)]
struct Run {
    regex: Value,
    text: Value,
    subject: Subject,
    positions: OnceCell<Option<Positions>>,
    pattern: Rc<Pattern>,
    /// An empty match does not move the next search on: it only may not be empty there again.
    retries_empty: bool,
}

fn prepare(ctx: &Context, regex: &Value, text: &Value) -> Res<Run> {
    let Some(pattern) = with(regex, |c| c.pattern.clone()) else { return ctx.raise(TYPE) };
    let retries_empty = pattern.program.options().dialect == Dialect::Python;
    let text = text_value(ctx, text)?;
    let Some(t) = ctx.text_of(&text) else { return ctx.raise(TYPE) };
    let subject = Subject::new(ctx, &t, pattern.unicode)?;
    Ok(Run { regex: regex.clone(), text, subject, positions: OnceCell::new(), pattern, retries_empty })
}

/// A nested operation can take its own runner. No borrow of a managed
/// payload spans the search or the construction of its results.
struct Matcher<'a> {
    run: &'a Run,
    idle: &'a core::cell::Cell<Runner>,
    runner: Runner,
}

impl Drop for Matcher<'_> {
    fn drop(&mut self) {
        self.idle.set(core::mem::take(&mut self.runner));
    }
}

impl Matcher<'_> {
    #[inline(never)]
    fn following(&mut self, ctx: &Context, next: &mut (usize, bool)) -> Res<Option<Places<'_>>> {
        let run = self.run;
        let (start, must_advance) = *next;
        if start > run.subject.len() { return Ok(None); }
        let opts = ExecOptions { start, end: None, mode: run.default_mode(), must_advance };
        let Some(found) = self.search(ctx, opts)? else { return Ok(None) };
        *next = run.after(found.whole());
        Ok(Some(found))
    }

    #[inline(always)]
    fn search(&mut self, ctx: &Context, opts: ExecOptions) -> Res<Option<Places<'_>>> {
        let result = match &self.run.subject {
            Subject::Bytes(t) => self.runner.exec(&self.run.pattern.program, t.bytes(), &opts),
            _ => self.search_wide(&opts),
        };
        match result {
            Ok(found) => Ok(found),
            Err(BacktrackLimit) => ctx.raise(abi::STACK_LIMIT),
        }
    }

    #[inline(never)]
    fn search_wide(&mut self, opts: &ExecOptions) -> Result<Option<Places<'_>>, BacktrackLimit> {
        let program = &self.run.pattern.program;
        match &self.run.subject {
            Subject::Bytes(t) => self.runner.exec(program, t.bytes(), opts),
            Subject::Units(_, units) => self.runner.exec(program, &units[..], opts),
            Subject::Points(_, points) => self.runner.exec(program, points.elements(), opts),
            Subject::Characters(_, elems) => self.runner.exec(program, &elems[..], opts),
        }
    }
}

impl Run {
    fn matcher<'a>(&'a self, ctx: &'a Context) -> Matcher<'a> {
        let idle = &ctx.state().patterns.runner;
        Matcher { run: self, idle, runner: idle.take() }
    }

    fn default_mode(&self) -> Mode {
        if self.pattern.sticky { Mode::Match } else { Mode::Search }
    }

    /// The text units covered by a span of elements.
    fn units(&self, span: (usize, usize)) -> (usize, usize) {
        (self.subject.unit(span.0), self.subject.unit(span.1))
    }

    #[inline]
    fn piece(&self, span: (usize, usize)) -> Cow<'_, [u8]> {
        if span.0 == span.1 { return Cow::Borrowed(&[]); }
        if let Subject::Bytes(t) = &self.subject { return Cow::Borrowed(&t.bytes()[span.0..span.1]); }
        self.wide_piece(span)
    }

    /// Locate wide ranges only when their bytes are needed. Short subjects
    /// and a refused index allocation use the ordinary scan.
    #[inline(never)]
    fn wide_piece(&self, span: (usize, usize)) -> Cow<'_, [u8]> {
        let t = self.subject.original();
        let (from, to) = self.units(span);
        let Some(s) = t.str() else { return t.slice(from, to) };
        let Some(index) = self.positions.get_or_init(|| {
            let units = self.subject.unit(self.subject.len());
            if t.mode == UTF16 {
                PosIndex::try_for_units(s, units).map(Positions::Units)
            } else {
                PosIndex::try_for_units(s, units).map(Positions::Characters)
            }
        }) else { return t.slice(from, to) };
        let locate = |at| match index {
            Positions::Units(idx) => idx.locate(s, at),
            Positions::Characters(idx) => idx.locate(s, at),
        };
        t.between(locate(from), locate(to))
    }

    fn slice(&self, ctx: &Context, span: Option<(usize, usize)>) -> Res<Value> {
        let Some(span) = span else { return Ok(Value::NIL) };
        if span == (0, self.subject.len()) { return Ok(self.text.clone()); }
        let t = self.subject.original();
        match self.piece(span) {
            Cow::Borrowed(bytes) => match Value::short(t.mode, bytes) {
                Some(v) => Ok(v),
                None => super::super::text::piece(ctx, t, bytes),
            },
            Cow::Owned(bytes) => super::super::text::cut(ctx, t.mode, &bytes),
        }
    }

    /// Where the search after a match goes on, and whether it may not find an empty match there.
    fn after(&self, (start, end): (usize, usize)) -> (usize, bool) {
        if end != start { (end, false) } else if self.retries_empty { (end, true) } else { (end + 1, false) }
    }

    /// Every match from element `from`, at most `limit`.
    fn scan(&self, ctx: &Context, from: usize, limit: usize, mut each: impl FnMut(Places<'_>) -> Res<()>) -> Res<usize> {
        let mut matcher = self.matcher(ctx);
        let mut count = 0;
        let mut next = (from, false);
        while count < limit {
            let Some(found) = matcher.following(ctx, &mut next)? else { break };
            each(found)?;
            count += 1;
        }
        Ok(count)
    }

    fn captures(&self, ctx: &Context, found: Places<'_>, extra: usize) -> Res<Vec<Value>> {
        let mut texts = Vec::new();
        reserve(ctx, &mut texts, found.groups() + 1 + extra)?;
        for group in 0..=found.groups() { texts.push(self.slice(ctx, found.get(group))?); }
        Ok(texts)
    }

    /// The captures by group name, or NIL when the expression has no named groups.
    #[inline]
    fn named(&self, ctx: &Context, texts: &[Value]) -> Res<Value> {
        if self.pattern.program.names.is_empty() { Ok(Value::NIL) } else { self.by_name(ctx, texts) }
    }

    #[inline(never)]
    fn by_name(&self, ctx: &Context, texts: &[Value]) -> Res<Value> {
        // Where objects inherit, a name that no group has must not be found in a prototype.
        let table = if ctx.rules().has(Rules::PROTOTYPE_FIELD) {
            ctx.new_object_with(abi::OBJECT, &Value::plain(Word { tag: abi::NULL, aux: 0, bits: 0 }))?
        } else {
            record(ctx)?
        };
        for (name, group) in &self.pattern.program.names {
            let key = ctx.new_text(name)?;
            if ctx.raw_get(&table, &key)?.is_some_and(|v| !v.is_nil()) { continue; }
            ctx.raw_set(&table, key, texts.get(*group).cloned().unwrap_or(Value::NIL))?;
        }
        Ok(table)
    }

    fn parts(&self, ctx: &Context, found: Places<'_>) -> Res<(Vec<Value>, Value, Value)> {
        let texts = self.captures(ctx, found, 0)?;
        let groups = self.named(ctx, &texts)?;
        let spans = self.spans(ctx, found)?;
        Ok((texts, groups, spans))
    }

    /// The positions of the captures, or NIL when nobody asked for them.
    fn spans(&self, ctx: &Context, found: Places<'_>) -> Res<Value> {
        if !self.pattern.indices { return Ok(Value::NIL); }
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
        Ok(list)
    }

    /// `[captures, index, end, groups, spans]`.
    fn record(&self, ctx: &Context, found: Places<'_>) -> Res<Value> {
        let (texts, groups, spans) = self.parts(ctx, found)?;
        let (from, to) = self.units(found.whole());
        let (index, end) = (index_out(ctx, from), int_out(ctx, to as i64));
        sequence(ctx, vec![sequence(ctx, texts)?, index, end, groups, spans])
    }

    fn fields(&self) -> &'static [&'static str] {
        if self.pattern.indices { &["index", "input", "groups", "indices"] } else { &["index", "input", "groups"] }
    }

    /// The shape of results, unless they are like other lists.
    fn result_shape<'a>(&self, ctx: &'a Context) -> Res<Option<&'a Rc<Shape>>> {
        if keyed_sequences(ctx) || !ctx.rules().has(Rules::FIELDS_ARE_KEYS) || ctx.rules().has(Rules::NIL_REMOVES) { return Ok(None); }
        let shape = &ctx.state().patterns.results[usize::from(self.pattern.indices)];
        if shape.get().is_none() {
            let new = Shape::shared_fields(ctx, abi::LIST, self.fields())?;
            // It is there already if making the names came by here.
            let _ = shape.set(new);
        }
        Ok(shape.get())
    }

    fn result(&self, ctx: &Context, found: Places<'_>) -> Res<Value> {
        let index = index_out(ctx, self.subject.unit(found.whole().0));
        if let Some(shape) = self.result_shape(ctx)? {
            let mut list = ctx.fielded_list(shape, found.groups() + 1)?;
            for group in 0..=found.groups() {
                let text = self.slice(ctx, found.get(group))?;
                list.items.push(text);
            }
            let groups = self.named(ctx, &list.items)?;
            if self.pattern.indices {
                let spans = self.spans(ctx, found)?;
                list.fill_all([index, self.text.clone(), groups, spans]);
            } else {
                list.fill_all([index, self.text.clone(), groups]);
            }
            return Ok(ctx.new_placed(list));
        }
        let (texts, groups, spans) = self.parts(ctx, found)?;
        let values = [index, self.text.clone(), groups, spans];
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
}

impl Matches {
    pub(in crate::managed::dynamic) fn owners(&self) -> [&Value; 2] { [&self.run.regex, &self.run.text] }

    pub(in crate::managed::dynamic) fn advance(&mut self, ctx: &Context) -> Res<Option<Value>> {
        let mut matcher = self.run.matcher(ctx);
        // A failed allocation must not consume a match that was never returned.
        let mut next = self.next;
        let Some(m) = matcher.following(ctx, &mut next)? else { return Ok(None) };
        let result = self.run.result(ctx, m)?;
        self.next = next;
        Ok(Some(result))
    }

    pub(in crate::managed::dynamic) fn remaining(&mut self, ctx: &Context) -> Res<Vec<Value>> {
        let mut out = Vec::new();
        let mut matcher = self.run.matcher(ctx);
        while let Some(m) = matcher.following(ctx, &mut self.next)? {
            ctx.push(&mut out, self.run.result(ctx, m)?)?;
        }
        Ok(out)
    }
}

pub(super) fn matches(ctx: &Context, regex: &Value, text: &Value) -> Res<Value> {
    let run = prepare(ctx, regex, text)?;
    let start = position(regex).map_or(0, |p| p.1);
    let Some(from) = start_of(ctx, &run, Some(start as i64)) else { return new_cursor(ctx, Cursor::Done) };
    new_cursor(ctx, Cursor::Matches(ctx.boxed(Matches { run, next: (from, false) })?))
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
    let mut matcher = run.matcher(ctx);
    matcher.search(ctx, opts)?.map(take).transpose()
}

fn exec(ctx: &Context, args: &[Value]) -> Res<Value> {
    let run = prepare(ctx, &arg(args, 0), &arg(args, 1))?;
    Ok(first_match(ctx, &run, opt_int(ctx, args, 2)?, args, |m| run.record(ctx, m))?.unwrap_or(Value::NIL))
}

fn test(ctx: &Context, args: &[Value]) -> Res<Value> {
    let run = prepare(ctx, &arg(args, 0), &arg(args, 1))?;
    Ok(Value::bool(first_match(ctx, &run, opt_int(ctx, args, 2)?, args, |_| Ok(()))?.is_some()))
}

/// What the method `id` of an expression does with a text. None, with nothing done, for anything else.
pub(in crate::managed::dynamic) fn method(ctx: &Context, id: Intrinsic, on: &Value, text: &Value) -> Option<Res<Value>> {
    if !matches!(id, Intrinsic::PatternTest | Intrinsic::PatternExec) || !text.is_text() { return None; }
    with(on, |_| ())?;
    Some(next_match(ctx, on, text, id == Intrinsic::PatternTest))
}

/// The span of the first match of `regex` in `text` from the unit `start` on, without a copy of either. None when a unit
/// of the text is no byte of it, or when positions count from one.
fn plain_match(ctx: &Context, regex: &Value, text: &Value, start: usize) -> Option<Res<Option<(usize, usize)>>> {
    let rules = ctx.rules();
    if rules.index() == crate::aot_abi::ONE_BASED { return None; }
    let pattern = with(regex, |c| c.pattern.clone())?;
    let mode = if pattern.sticky { Mode::Match } else { Mode::Search };
    super::super::text::with_unit_bytes(text, rules.units(), |bytes| {
        let idle = &ctx.state().patterns.runner;
        let mut runner = idle.take();
        let found = runner.exec(&pattern.program, bytes, &ExecOptions { start, end: None, mode, must_advance: false }).map(|m| m.map(|m| m.whole()));
        idle.set(runner);
        found.or_else(|BacktrackLimit| ctx.raise(abi::STACK_LIMIT))
    })
}

/// Exec and test advance the same position. Only exec needs the capture record.
pub(super) fn next_match(ctx: &Context, regex: &Value, text: &Value, test: bool) -> Res<Value> {
    let Some((stateful, last)) = position(regex) else { return ctx.raise(TYPE) };
    if let Some(found) = if test { plain_match(ctx, regex, text, if stateful { last } else { 0 }) } else { None } {
        let found = found?;
        if stateful { store_position(regex, found.map_or(0, |span| span.1)); }
        return Ok(Value::bool(found.is_some()));
    }
    let run = prepare(ctx, regex, text)?;
    let start = if stateful { last as i64 } else { 0 };
    let found = first_match(ctx, &run, Some(start), &[], |m| {
        let value = if test { Value::bool(true) } else { run.result(ctx, m)? };
        Ok((value, run.subject.unit(m.whole().1)))
    })?;
    if stateful { store_position(regex, found.as_ref().map_or(0, |p| p.1)); }
    Ok(found.map_or(if test { Value::bool(false) } else { Value::NULL }, |p| p.0))
}

pub(super) fn search_index(ctx: &Context, regex: &Value, text: &Value) -> Res<Value> {
    if let Some(found) = plain_match(ctx, regex, text, 0) { return Ok(found?.map_or_else(|| int_out(ctx, -1), |span| index_out(ctx, span.0))); }
    let run = prepare(ctx, regex, text)?;
    let at = first_match(ctx, &run, Some(0), &[], |m| Ok(index_out(ctx, run.subject.unit(m.whole().0))))?;
    Ok(at.unwrap_or_else(|| int_out(ctx, -1)))
}

pub(super) fn whole_matches(ctx: &Context, regex: &Value, text: &Value) -> Res<Value> {
    store_position(regex, 0);
    let run = prepare(ctx, regex, text)?;
    let mut out = Vec::new();
    run.scan(ctx, 0, usize::MAX, |m| ctx.push(&mut out, run.slice(ctx, Some(m.whole()))?))?;
    if out.is_empty() { Ok(Value::NULL) } else { sequence(ctx, out) }
}

fn match_all(ctx: &Context, args: &[Value]) -> Res<Value> {
    let run = prepare(ctx, &arg(args, 0), &arg(args, 1))?;
    let Some(start) = start_of(ctx, &run, opt_int(ctx, args, 2)?) else { return sequence(ctx, Vec::new()) };
    let mut records = Vec::new();
    run.scan(ctx, start, usize::MAX, |m| ctx.push(&mut records, run.record(ctx, m)?))?;
    sequence(ctx, records)
}

// ---- replace and split ------------------------------------------------------------------------

/// A piece of what takes the place of a match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Piece<'t> { Text(&'t [u8]), Before, After, Group(usize), Named(&'t str) }

/// Split once, even when expanding into text units instead of bytes.
fn pieces(template: &str, groups: usize, named: bool) -> Vec<Piece<'_>> {
    let bytes = template.as_bytes();
    let digit = |at: usize| bytes.get(at).filter(|b| b.is_ascii_digit()).map(|b| usize::from(b - b'0'));
    let mut out = Vec::new();
    let (mut start, mut i) = (0, 0);
    while i + 1 < bytes.len() {
        let found = if bytes[i] != b'$' { None } else {
            match bytes[i + 1] {
                b'$' => Some((Piece::Text(b"$"), 2)),
                b'&' => Some((Piece::Group(0), 2)),
                b'<' if named => template[i + 2..].find('>').map(|end| (Piece::Named(&template[i + 2..i + 2 + end]), end + 3)),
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

impl Piece<'_> {
    fn span(self, run: &Run, m: Places<'_>) -> Option<(usize, usize)> {
        match self {
            Self::Text(_) => None,
            Self::Before => Some((0, m.whole().0)),
            Self::After => Some((m.whole().1, run.subject.len())),
            Self::Group(n) => m.get(n),
            Self::Named(name) => run.pattern.program.names.iter().filter(|(s, _)| s == name).find_map(|(_, n)| m.get(*n)),
        }
    }
}

/// A text that is put together from pieces in the spelling `mode`.
struct Joined {
    out: Vec<u8>,
    mode: u32,
    /// Whether two pieces can meet in the middle of a surrogate pair, and whether any did.
    halves: bool,
    repair: bool,
}

impl Joined {
    #[inline]
    fn add(&mut self, ctx: &Context, more: &[u8]) -> Res<()> {
        if more.len() > ctx.text_budget().saturating_sub(self.out.len()) { return ctx.oversized("string length"); }
        if self.halves && !self.repair { self.repair = crate::managed::text::seam(self.mode, &self.out, more); }
        if more.len() > self.out.capacity() - self.out.len() { reserve(ctx, &mut self.out, more.len())?; }
        lumen_common::scan::append_short(&mut self.out, more);
        Ok(())
    }

    fn finish(self, ctx: &Context) -> Res<Value> {
        if self.repair { super::super::text::make(ctx, &self.out) } else { super::super::text::cut(ctx, self.mode, &self.out) }
    }
}

struct Replacements<'a> {
    run: &'a Run,
    limit: usize,
    pattern: bool,
}

impl Replacements<'_> {
    /// Set the final search position before any callback, including one that throws.
    fn scan(&self, ctx: &Context, mut each: impl FnMut(Places<'_>) -> Res<()>) -> Res<usize> {
        let run = self.run;
        let everywhere = self.pattern && global(&run.regex);
        if everywhere { store_position(&run.regex, 0); }
        if !self.pattern || everywhere || !run.pattern.sticky { return run.scan(ctx, 0, self.limit, each); }
        let last = position(&run.regex).map_or(0, |p| p.1);
        let mut end = 0;
        let mut count = 0;
        if let Some(from) = start_of(ctx, run, Some(last as i64)) {
            count = run.scan(ctx, from, self.limit, |m| {
                end = run.subject.unit(m.whole().1);
                each(m)
            })?;
        }
        store_position(&run.regex, end);
        Ok(count)
    }

    fn template(&self, ctx: &Context, template: &Value, expands: bool) -> Res<[Value; 2]> {
        let run = self.run;
        let Some(with) = ctx.text_of(template) else { return ctx.raise(TYPE) };
        let pieces = if expands {
            let Some(s) = with.str().or_else(|| core::str::from_utf8(with.bytes()).ok()) else { return ctx.raise(ENCODING) };
            pieces(s, run.pattern.program.ngroups, !run.pattern.program.names.is_empty())
        } else {
            vec![Piece::Text(with.bytes())]
        };
        let t = run.subject.original();
        let direct = with.mode == t.mode && t.mode == ctx.rules().units() && !with.symbol && !t.symbol;
        let (mut last, len) = (0usize, run.subject.len());
        if direct {
            // A cut may expose half a pair even if the original spelling is canonical.
            let halves = t.mode == UTF16 && (!matches!(run.subject, Subject::Bytes(_)) || with.bytes().contains(&lumen_common::smuggle::LEAD));
            let mut joined = Joined { out: Vec::new(), mode: t.mode, halves, repair: false };
            let count = self.scan(ctx, |m| {
                let (start, end) = m.whole();
                joined.add(ctx, &run.piece((last, start)))?;
                for &piece in &pieces {
                    if let Piece::Text(t) = piece { joined.add(ctx, t)?; }
                    else if let Some(span) = piece.span(run, m) { joined.add(ctx, &run.piece(span))?; }
                }
                last = end;
                Ok(())
            })?;
            if count == 0 { return Ok([run.text.clone(), int_out(ctx, 0)]); }
            joined.add(ctx, &run.piece((last, len)))?;
            return Ok([joined.finish(ctx)?, int_out(ctx, count as i64)]);
        }
        let mut parts = Vec::new();
        let mut put = |value: Value| ctx.push(&mut parts, value);
        let part = |span: (usize, usize)| if span.0 == span.1 { Ok(None) } else { run.slice(ctx, Some(span)).map(Some) };
        let count = self.scan(ctx, |m| {
            let (start, end) = m.whole();
            part((last, start))?.map(&mut put).transpose()?;
            for &piece in &pieces {
                match piece {
                    Piece::Text(_) if !expands => put(template.clone())?,
                    Piece::Text(t) => put(super::super::text::cut(ctx, with.mode, t)?)?,
                    _ => if let Some(span) = piece.span(run, m) { part(span)?.map(&mut put).transpose()?; },
                }
            }
            last = end;
            Ok(())
        })?;
        if count == 0 { return Ok([run.text.clone(), int_out(ctx, 0)]); }
        part((last, len))?.map(&mut put).transpose()?;
        Ok([ctx.concat(&parts)?, int_out(ctx, count as i64)])
    }
}

pub(super) fn replace_pattern(ctx: &Context, regex: &Value, text: &Value, replacement: &Value, all: bool) -> Res<Value> {
    let run = prepare(ctx, regex, text)?;
    let limit = if all || global(regex) { usize::MAX } else { 1 };
    let scan = Replacements { run: &run, limit, pattern: true };
    let [value, _] = replace_with(ctx, scan, replacement, abi::REGEX_TEMPLATE)?;
    Ok(value)
}

fn replace(ctx: &Context, args: &[Value]) -> Res<Value> {
    let run = prepare(ctx, &arg(args, 0), &arg(args, 1))?;
    let flags = opt_int(ctx, args, 3)?.unwrap_or(0) as u32;
    let limit = if flags & abi::REGEX_ALL == 0 {
        1
    } else {
        opt_int(ctx, args, 4)?.filter(|n| *n > 0).map_or(usize::MAX, |n| n as usize)
    };
    let scan = Replacements { run: &run, limit, pattern: false };
    give_all(ctx, replace_with(ctx, scan, &arg(args, 2), flags)?)
}

fn replace_with(ctx: &Context, scan: Replacements<'_>, replacement: &Value, flags: u32) -> Res<[Value; 2]> {
    if !ctx.is_callable(replacement) {
        return scan.template(ctx, &text_value(ctx, replacement)?, flags & abi::REGEX_TEMPLATE != 0);
    }
    let run = scan.run;
    // Keep only offsets until the search has finished. The first call can
    // change the expression or throw, and must already see its final position.
    let mut found = Vec::new();
    let count = scan.scan(ctx, |m| {
        reserve(ctx, &mut found, m.numbers().len())?;
        found.extend_from_slice(m.numbers());
        Ok(())
    })?;
    if found.is_empty() { return Ok([run.text.clone(), int_out(ctx, 0)]); }
    let mut pieces = Vec::new();
    let mut last = 0usize;
    for numbers in found.chunks_exact(2 * (run.pattern.program.ngroups + 1)) {
        let m = Places::of(numbers);
        let (start, end) = m.whole();
        if last != start { ctx.push(&mut pieces, run.slice(ctx, Some((last, start)))?)?; }
        let list = flags & abi::REGEX_LIST_ARGUMENTS != 0;
        let mut texts = run.captures(ctx, m, if list { 0 } else { 3 })?;
        let groups = run.named(ctx, &texts)?;
        let (index, whole) = (index_out(ctx, run.subject.unit(start)), run.text.clone());
        let result = if list {
            call_with(ctx, replacement, &[sequence(ctx, texts)?, index, whole, groups])?
        } else {
            texts.extend([index, whole]);
            if !groups.is_nil() { texts.push(groups); }
            call_with(ctx, replacement, &texts)?
        };
        ctx.push(&mut pieces, text_value(ctx, &result)?)?;
        last = end;
    }
    ctx.push(&mut pieces, run.slice(ctx, Some((last, run.subject.len())))?)?;
    Ok([ctx.concat(&pieces)?, int_out(ctx, count as i64)])
}

fn split(ctx: &Context, args: &[Value]) -> Res<Value> {
    let run = prepare(ctx, &arg(args, 0), &arg(args, 1))?;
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
    let mut matcher = run.matcher(ctx);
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
    fn repeated_literals_share_only_the_program_and_bound_what_they_keep() {
        with_names(rules(), &["(?<digits>[0-9]+)", "gi", "g"], |ctx| {
            let make = |flags| compile(ctx, &[ctx.constant(0).clone(), ctx.constant(flags).clone()]).unwrap();
            let pattern = |v: &Value| with(v, |c| c.pattern.clone()).unwrap();
            let (a, b, other) = (make(1), make(1), make(2));
            assert!(!a.same(&b));
            assert!(Rc::ptr_eq(&pattern(&a), &pattern(&b)));
            assert!(!Rc::ptr_eq(&pattern(&a), &pattern(&other)));
            let input = ctx.new_text("a123").unwrap();
            assert_eq!(next_match(ctx, &a, &input, true).unwrap().as_bool(), Some(true));
            assert_eq!(position(&a), Some((true, 4)));
            assert_eq!(position(&b), Some((true, 0)));
            for i in 0..=KEPT {
                let source = ctx.new_text(&alloc::format!("x{i}")).unwrap();
                drop(compile(ctx, &[source]).unwrap());
            }
            assert_eq!(ctx.state().patterns.recent.borrow().len(), KEPT);
            assert!(!Rc::ptr_eq(&pattern(&a), &pattern(&make(1))));
            assert_eq!(next_match(ctx, &b, &input, true).unwrap().as_bool(), Some(true));
        });
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn an_expression_that_is_a_constant_is_matched_by_its_code_and_compiled_once() {
        use crate::managed::dynamic::{image::tests::{with_image, with_patterns}, lumen_v1_module_code, Body};
        /// Finds what is between the first element and the last one, which no pattern of the test does.
        unsafe extern "C" fn code(call: *mut native::Call) -> u64 {
            let slots = (&raw mut (*call).slots).cast::<u32>();
            slots.write(1);
            slots.add(1).write((*call).end as u32 - 1);
            1
        }
        use lumen_common::regex::native;
        with_image(&with_patterns(rules(), &[[0, 1], [0, 2]]), |ctx| {
            // SAFETY: it is called as what it is.
            let body = unsafe { core::mem::transmute::<native::Entry, Body>(code) };
            let give = |n: u32| unsafe { lumen_v1_module_code(core::ptr::from_ref(ctx).cast_mut(), n | abi::PATTERN_CODE, body) };
            assert_eq!([0, 6].map(give), [crate::managed::OK; 2]);
            assert_eq!([3, 8].map(give), [crate::managed::INVALID; 2]);
            let make = |flags| compile(ctx, &[ctx.constant(0).clone(), ctx.constant(flags).clone()]).unwrap();
            let found = |re: &Value, text: &str| {
                let run = prepare(ctx, re, &ctx.new_text(text).unwrap()).unwrap();
                let whole = run.matcher(ctx).following(ctx, &mut (0, false)).unwrap().map(|m| m.whole());
                whole
            };
            let (narrow, wide) = (make(1), make(2));
            assert_eq!((found(&narrow, "xyaaz"), found(&wide, "xyaaz")), (Some((1, 4)), Some((2, 4))));
            assert_eq!((found(&narrow, "xyaa\u{e9}"), found(&wide, "xyaa\u{1f600}")), (Some((2, 4)), Some((2, 4))));
            let pattern = |v: &Value| with(v, |c| c.pattern.clone()).unwrap();
            for i in 0..=KEPT { drop(compile(ctx, &[ctx.new_text(&alloc::format!("x{i}")).unwrap()]).unwrap()); }
            assert!(Rc::ptr_eq(&pattern(&narrow), &pattern(&make(1))) && !Rc::ptr_eq(&pattern(&narrow), &pattern(&wide)));
        });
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
    fn a_method_without_a_call_looks_only_into_texts() {
        use Intrinsic as I;
        with_names(rules(), &[], |ctx| {
            let text = |s: &str| ctx.new_text(s).unwrap();
            let re = compile(ctx, &[text("b"), text("g")]).unwrap();
            let kinds = crate::kind::Kinds::of(&[abi::ON_REGEX]);
            let run = |id: I, on: &Value, v: &Value| ctx.method(id, kinds, &[on.clone(), v.clone()]);
            let found = run(I::PatternExec, &re, &text("abc")).unwrap().unwrap();
            assert!(ctx.identical(&snapshot(ctx, &found).unwrap()[0], &text("b")));
            assert_eq!(position(&re), Some((true, 2)));
            assert_eq!(run(I::PatternTest, &re, &text("abc")).unwrap().unwrap().as_bool(), Some(false));
            assert!(run(I::PatternExec, &re, &text("c")).unwrap().unwrap().word() == Value::NULL.word());
            for (id, on, v) in [(I::PatternTest, &re, &Value::int(1)), (I::PatternTest, &text("b"), &text("b")), (I::PatternSplit, &re, &text("b"))] {
                assert!(run(id, on, v).is_none());
            }
            assert!(ctx.method(I::PatternTest, crate::kind::Kinds::of(&[abi::ON_TEXT]), &[re.clone(), text("b")]).is_none());
        });
    }

    #[test]
    fn a_start_on_either_unit_names_the_same_point_only_in_whole_character_mode() {
        with_names(rules(), &[], |ctx| {
            let t = ctx.text_of(&ctx.new_text("x😀z").unwrap()).unwrap();
            let units = Subject::new(ctx, &t, false).unwrap();
            assert!(matches!(units, Subject::Units(..)));
            assert_eq!((units.len(), units.element(2)), (4, 2));
            let points = Subject::new(ctx, &t, true).unwrap();
            assert_eq!((points.len(), points.element(2), points.unit(2)), (3, 1, 3));
            let t = ctx.text_of(&ctx.new_text("éΩ").unwrap()).unwrap();
            assert!(matches!(Subject::new(ctx, &t, true).unwrap(), Subject::Units(..)));
        });
    }

    #[test]
    fn long_captures_keep_only_a_bounded_root_and_survive_the_result() {
        with_names(rules(), &[], |ctx| {
            let text = |s: &str| ctx.new_text(s).unwrap();
            let re = compile(ctx, &[text("(a+)")]).unwrap();
            let capture = {
                let input = text(&alloc::format!("!{}?", "a".repeat(512)));
                let result = next_match(ctx, &re, &input, false).unwrap();
                let parts = snapshot(ctx, &result).unwrap();
                let root = ctx.text_of(&input).unwrap();
                let group = ctx.text_of(&parts[1]).unwrap();
                assert!(group.buffer.is_view());
                assert_eq!(group.bytes().as_ptr(), root.bytes()[1..].as_ptr());
                parts[1].clone()
            };
            let inner = ctx.text_slice(&capture, 32, 256).unwrap();
            drop(capture);
            assert_eq!(inner.with_text(|t| t.buffer.is_view()), Some(true));
            let small = ctx.text_slice(&inner, 1, 65).unwrap();
            assert_eq!(small.with_text(|t| t.buffer.is_view()), Some(false));
            assert!(ctx.identical(&small, &text(&"a".repeat(64))));
            let rope = ctx.concat(&[inner.clone(), inner]).unwrap();
            assert!(ctx.identical(&rope, &text(&"a".repeat(448))));
        });
    }

    #[test]
    fn match_fields_outlive_the_cursor_that_shared_the_shape() {
        with_names(rules(), &[], |ctx| {
            let text = |s: &str| ctx.new_text(s).unwrap();
            let re = compile(ctx, &[text("a"), text("g")]).unwrap();
            let it = matches(ctx, &re, &text("aba")).unwrap();
            let first = ctx.advance(&it).unwrap().unwrap();
            let last = ctx.advance(&it).unwrap().unwrap();
            assert!(ctx.advance(&it).unwrap().is_none());
            drop(it);
            for (record, index) in [(first, 0), (last, 2)] {
                assert_eq!(ctx.raw_get(&record, &text("index")).unwrap().unwrap().as_index(), Some(index));
                assert!(ctx.identical(&ctx.raw_get(&record, &text("input")).unwrap().unwrap(), &text("aba")));
            }
        });
    }

    #[test]
    fn a_match_survives_collection_and_a_failed_result_allocation() {
        use crate::managed::dynamic::image::tests::with_rules_budget;
        with_rules_budget(rules(), 32, 8, |ctx| {
            let text = |s: &str| ctx.new_text(s).unwrap();
            let it = matches(ctx, &compile(ctx, &[text("a"), text("g")]).unwrap(), &text("abaa")).unwrap();
            let other = it.clone();
            let mut held = Vec::new();
            while ctx.heap.live_objects() < 32 {
                held.push(ctx.new_list(abi::LIST, vec![]).unwrap());
            }
            assert_eq!(ctx.advance(&it).err(), Some(crate::aot_abi::RESOURCE));
            assert_eq!(ctx.pending.take(), crate::aot_abi::ALLOCATION);
            drop(held);
            for (it, expected) in [(&other, 0), (&it, 2), (&other, 3)] {
                ctx.heap.set_due(ctx.heap.live_objects());
                let result = ctx.advance(it).unwrap().unwrap();
                assert_eq!(ctx.raw_get(&result, &text("index")).unwrap().unwrap().as_index(), Some(expected));
            }
            assert!(ctx.advance(&it).unwrap().is_none());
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
        fn pieces(template: &str, groups: usize) -> Vec<Piece<'_>> { super::pieces(template, groups, false) }
        assert_eq!(pieces("$2-$1", 2), [Group(2), Text(b"-"), Group(1)]);
        assert_eq!(pieces("a$$b$&$`$'", 0), [Text(b"a"), Text(b"$"), Text(b"b"), Group(0), Before, After]);
        assert_eq!(pieces("$12$01$10", 1), [Group(1), Text(b"2"), Group(1), Group(1), Text(b"0")]);
        assert_eq!(pieces("$0$3$<x>$", 2), [Text(b"$0$3$<x>$")]);
        assert_eq!(pieces("$12", 12), [Group(12)]);
        assert!(pieces("", 1).is_empty());
    }

    #[test]
    fn indexed_cuts_preserve_both_halves_across_a_checkpoint() {
        with_names(rules(), &[], |ctx| {
            let text = |s: &str| ctx.new_text(s).unwrap();
            let input = text(&alloc::format!("{}😀{}", "é".repeat(63), "中".repeat(80)));
            let re = compile(ctx, &[text("(.)"), text("g")]).unwrap();
            let run = prepare(ctx, &re, &input).unwrap();
            assert!(run.positions.get().is_none());
            for span in [(62, 64), (64, 65), (65, 145), (63, 65), (63, 64), (0, 1)] {
                let expected = ctx.text_slice(&input, span.0, span.1).unwrap();
                assert!(ctx.identical(&run.slice(ctx, Some(span)).unwrap(), &expected));
            }
            assert!(matches!(run.positions.get(), Some(Some(Positions::Units(_)))));
            let same = replace_pattern(ctx, &re, &input, &text("$1"), false).unwrap();
            assert!(ctx.identical(&same, &input));
            let re = compile(ctx, &[text("(😀)(中)"), text("gu")]).unwrap();
            let changed = replace_pattern(ctx, &re, &input, &text("$2-$1"), false).unwrap();
            let expected = text(&alloc::format!("{}中-😀{}", "é".repeat(63), "中".repeat(79)));
            assert!(ctx.identical(&changed, &expected));
        });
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
            // Wide subjects and named groups use the same template pieces.
            assert_eq!(run("(b)", "\u{e9}b", "$1$1", all), "\u{e9}bb");
            assert_eq!(run("(?<x>b)", "ab", "$<x>$<x>", all), "abb");
            assert_eq!(run("(?<x>b)|c", "ébéc", "[$<x>$<missing>]", all), "é[b]é[]");
            assert_eq!(run("(.+)", "é", "", all), "");
            assert_eq!(run("(a)(b)?(c)?(d)?", "\u{e9}abcd a", "$4-$2", all), "\u{e9}d-b -");
        });
    }
}
