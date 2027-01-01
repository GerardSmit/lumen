//! JSON text, over the shared reader and quoting of `lumen_common::json` (ids 448..=463).
use super::super::{number, table::{Shape, Spelled, MAX_GROWN}, text::order_units, Short};
use super::*;
use alloc::{borrow::Cow, rc::Rc};
use lumen_common::integer::IntegerBuffer;
use lumen_common::json::{self, Constant, Escapes, Number, Quote, Sink, Str};
use lumen_common::scan::push_short;
use lumen_common::smuggle::{self, Spelling};

/// Nesting both directions accept before raising STACK_LIMIT.
const MAX_DEPTH: u32 = 512;
/// The most names, and shapes of objects or what tells their likes, kept while one text is read or written.
const KEPT_NAMES: usize = 32;
const KEPT_SHAPES: usize = 8;

#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    match id {
        Intrinsic::JsonParse => parse(ctx, args),
        Intrinsic::JsonStringify => stringify(ctx, args),
        _ => ctx.raise(UNSUPPORTED),
    }
}

fn failure(ctx: &Context, kind: u32) -> u32 {
    ctx.raise::<()>(kind).err().unwrap_or(EXCEPTION)
}

fn spelling(units: u32) -> Spelling {
    match units {
        UTF16 => Spelling::Utf16,
        CODE_POINTS => Spelling::CodePoints,
        _ => Spelling::Plain,
    }
}

fn text_str(t: &Text) -> Option<&str> {
    t.str().or_else(|| core::str::from_utf8(t.bytes()).ok())
}

/// JSON callbacks see a decimal position even when the sequence uses numeric keys.
fn index_name(ctx: &Context, i: usize) -> Res<Value> {
    ctx.new_spelled(IntegerBuffer::default().signed(i as i64))
}

/// Calls `f` on the arguments, with the receiver first when the function takes one.
fn call_on(ctx: &Context, f: &Value, receiver: &Value, args: &[Value]) -> Res<Value> {
    let Some(receiver) = ctx.receiver_for(f, receiver.clone())? else { return call_with(ctx, f, args) };
    let mut all = Vec::new();
    reserve(ctx, &mut all, args.len() + 1)?;
    all.push(receiver);
    all.extend(args.iter().cloned());
    ctx.call_value(f, all)
}

/// The value of a member as a program reads it.
fn member(ctx: &Context, on: &Value, key: &Value) -> Res<Value> {
    if matches!(on.table_kind(), Some(abi::OBJECT | abi::CLASS)) {
        Ok(ctx.lookup(on, key)?.map_or(Value::NIL, unhole))
    } else {
        ctx.get(on, key)
    }
}

// ---- parse ------------------------------------------------------------------------------------

struct Build<'c> {
    ctx: &'c Context,
    /// The members so far of the objects being read, those of an inner object after its outer ones.
    keys: Vec<Value>,
    values: Vec<Value>,
    /// Names that were read before, and where the next one is when an object is like the one before.
    names: Vec<Value>,
    next: usize,
    /// How many texts may still become names, of which a program has a limited number.
    makes: usize,
    shapes: Vec<Rc<Shape>>,
    depth: u32,
    units: u32,
    distinct_null: bool,
    double: bool,
    checked: bool,
}

impl Build<'_> {
    fn text(&self, s: Str<'_>) -> Res<Value> {
        if self.units == UTF16 && s.lone_surrogate {
            if let Some(fixed) = smuggle::canonicalize_utf16(&s.text) { return self.ctx.new_spelled(&fixed); }
        }
        self.ctx.new_spelled(&s.text)
    }

    /// Keep `key` as the one that comes next in an object like this one.
    fn follow(&mut self, key: &Value) -> Res<()> {
        if self.names.len() < KEPT_NAMES {
            self.ctx.push(&mut self.names, key.clone())?;
            self.next = self.names.len();
        }
        Ok(())
    }

    /// The object of the members from `start` on when all of its names are names of the program, which
    /// objects have a shape for. None, with the members left, for any other.
    fn shaped(&mut self, start: usize) -> Res<Option<Value>> {
        let (rules, count) = (self.ctx.rules(), self.keys.len() - start);
        if count == 0 || count > MAX_GROWN || !rules.has(Rules::TEXT_KEYS) || !rules.has(Rules::FIELDS_ARE_KEYS)
            || rules.has(Rules::NIL_REMOVES) && self.values[start..].iter().any(Value::is_nil) { return Ok(None); }
        let keys = &self.keys[start..];
        let known = self.shapes.iter().find(|s| s.names.len() == count && s.names.iter().zip(keys).all(|(a, b)| a.same(b))).cloned();
        let shape = match known {
            Some(shape) => shape,
            None => {
                let Some(shape) = self.ctx.t_shape_named(keys) else { return Ok(None) };
                if self.shapes.len() < KEPT_SHAPES { self.ctx.push(&mut self.shapes, shape.clone())?; }
                shape
            }
        };
        let mut table = self.ctx.fielded_table(abi::OBJECT, &shape, count)?;
        table.fill(self.values.drain(start..));
        self.keys.truncate(start);
        Ok(Some(self.ctx.new_fielded(table)))
    }
}

impl<'a> Sink<'a> for Build<'_> {
    type Value = Value;
    type Key = Value;
    /// Where its members start.
    type Object = usize;
    type Array = Vec<Value>;
    type Error = u32;

    fn error(&mut self, e: json::Error) -> u32 {
        failure(self.ctx, if e.kind == json::ErrorKind::TooDeep { abi::STACK_LIMIT } else { abi::MALFORMED })
    }
    fn enter(&mut self, _: bool) -> Result<(), u32> {
        self.depth += 1;
        if self.depth > MAX_DEPTH { return Err(failure(self.ctx, abi::STACK_LIMIT)); }
        Ok(())
    }
    fn leave(&mut self) { self.depth -= 1; }

    fn null(&mut self) -> Res<Value> { Ok(if self.distinct_null { Value::NULL } else { Value::NIL }) }
    fn bool(&mut self, b: bool) -> Res<Value> { Ok(Value::bool(b)) }
    fn number(&mut self, n: Number<'a>) -> Res<Value> {
        if self.double { return Ok(Value::num(n.to_f64())); }
        if !n.is_float {
            if let Some(i) = n.small_int() { return Ok(Value::int(i)); }
            if let Ok(i) = n.text.parse::<i64>() { return Ok(Value::int(i)); }
            if self.checked { return Err(failure(self.ctx, abi::OVERFLOW)); }
        }
        Ok(Value::num(n.to_f64()))
    }
    fn string(&mut self, s: Str<'a>) -> Res<Value> { self.text(s) }
    fn constant(&mut self, c: Constant) -> Res<Value> {
        Ok(Value::num(match c {
            Constant::NaN => f64::NAN,
            Constant::Infinity => f64::INFINITY,
            Constant::NegInfinity => f64::NEG_INFINITY,
        }))
    }

    fn object(&mut self) -> Res<usize> { Ok(self.keys.len()) }
    fn key(&mut self, s: Str<'a>) -> Res<Value> {
        if s.lone_surrogate { return self.text(s); }
        if let Some(key) = self.names.get(self.next).filter(|key| key.spells(s.text.as_bytes())) {
            self.next += 1;
            return Ok(key.clone());
        }
        let ctx = self.ctx;
        if let Some(key) = ctx.read_name(&s.text) {
            if let Some(at) = self.names.iter().position(|n| n.same(key)) { self.next = at + 1; } else { self.follow(key)?; }
            return Ok(key.clone());
        }
        if let Some(at) = self.names.iter().position(|key| key.spells(s.text.as_bytes())) {
            self.next = at + 1;
            return Ok(self.names[at].clone());
        }
        let mut key = self.ctx.new_spelled(&s.text)?;
        if self.ctx.name_hint(&key).is_none() {
            let hash = self.ctx.hash(&key)?;
            let mut name = self.ctx.program_name(&key, hash).filter(|n| !super::super::text::is_symbol(n));
            if name.is_none() && self.makes != 0 {
                self.makes -= 1;
                name = self.ctx.name_for(&key, hash).filter(|n| !super::super::text::is_symbol(n));
            }
            if let Some(name) = name { key = name; }
        }
        self.ctx.keep_read_name(&key);
        self.follow(&key)?;
        Ok(key)
    }
    fn member(&mut self, _: &mut usize, key: Value, v: Value) -> Res<()> {
        self.ctx.push(&mut self.keys, key)?;
        self.ctx.push(&mut self.values, v)
    }
    fn end_object(&mut self, start: usize) -> Res<Value> {
        if let Some(object) = self.shaped(start)? { return Ok(object); }
        if self.keys.len() - start > MAX_GROWN && self.ctx.rules().has(Rules::TEXT_KEYS) && !self.ctx.rules().has(Rules::NIL_REMOVES) {
            return self.ctx.t_dictionary(self.keys.drain(start..).zip(self.values.drain(start..)));
        }
        let object = record(self.ctx)?;
        for (key, v) in self.keys.drain(start..).zip(self.values.drain(start..)) { self.ctx.raw_set(&object, key, v)?; }
        Ok(object)
    }

    fn array(&mut self) -> Res<Vec<Value>> { Ok(Vec::new()) }
    fn element(&mut self, arr: &mut Vec<Value>, v: Value) -> Res<()> { self.ctx.push(arr, v) }
    fn end_array(&mut self, arr: Vec<Value>) -> Res<Value> { sequence(self.ctx, arr) }
}

fn parse(ctx: &Context, args: &[Value]) -> Res<Value> {
    let source = text_value(ctx, &arg(args, 0))?;
    let Some(text) = ctx.text_of(&source) else { return ctx.raise(TYPE) };
    let Some(src) = text_str(&text) else { return ctx.raise(ENCODING) };
    let bits = opt_int(ctx, args, 2)?.unwrap_or(0) as u32;
    let rules = ctx.rules();
    let units = rules.units();
    let options = json::Options {
        strict: bits & abi::JSON_LENIENT_STRINGS == 0,
        constants: bits & abi::JSON_ALLOW_CONSTANTS != 0,
        jsonc: bits & abi::JSON_COMMENTS != 0,
        spelling: spelling(units),
        ..json::Options::JSON
    };
    let mut sink = Build {
        ctx, keys: Vec::new(), values: Vec::new(), names: Vec::new(), next: 0, makes: MAX_GROWN, shapes: Vec::new(), depth: 0, units,
        distinct_null: rules.has(Rules::DISTINCT_NULL),
        double: rules.has(Rules::DOUBLE_NUMBERS),
        checked: rules.has(Rules::CHECKED_INTEGERS),
    };
    let root = json::Parser::new(src, options).document(&mut sink)?;
    let Some(reviver) = opt(args, 1).filter(|f| ctx.is_callable(f)) else { return Ok(root) };
    let holder = record(ctx)?;
    let key = ctx.new_text("")?;
    ctx.raw_set(&holder, key.clone(), root)?;
    revive(ctx, reviver, &holder, &key, &key, 0)
}

/// The reviver's result for `holder[access]`, after reviving everything below it.
fn revive(ctx: &Context, f: &Value, holder: &Value, access: &Value, shown: &Value, depth: u32) -> Res<Value> {
    if depth > MAX_DEPTH { return ctx.raise(abi::STACK_LIMIT); }
    let value = member(ctx, holder, access)?;
    match value.table_kind() {
        Some(abi::LIST | abi::TUPLE) => {
            for i in 0..ctx.length(&value)? {
                let name = index_name(ctx, i)?;
                revive_child(ctx, f, &value, &index_out(ctx, i), &name, depth)?;
            }
        }
        Some(abi::OBJECT | abi::MAP) => {
            for key in drain(ctx, &ctx.iterate_own(&value, 1)?)? {
                revive_child(ctx, f, &value, &key, &key, depth)?;
            }
        }
        _ => {}
    }
    call_on(ctx, f, holder, &[shown.clone(), value])
}

fn revive_child(ctx: &Context, f: &Value, parent: &Value, access: &Value, shown: &Value, depth: u32) -> Res<()> {
    let revived = revive(ctx, f, parent, access, shown, depth + 1)?;
    if revived.is_nil() {
        ctx.remove(parent, access)?;
    } else if matches!(parent.table_kind(), Some(abi::OBJECT | abi::CLASS)) {
        ctx.set_field(parent, access, revived)?;
    } else {
        ctx.set(parent, access.clone(), revived)?;
    }
    Ok(())
}

// ---- stringify --------------------------------------------------------------------------------

struct Writer<'c> {
    ctx: &'c Context,
    out: String,
    flags: u32,
    units: u32,
    budget: usize,
    indent: String,
    item: Cow<'static, str>,
    colon: Cow<'static, str>,
    quote: Quote,
    skips_nil: bool,
    replacer: Option<Value>,
    keep: Option<Vec<Value>>,
    method: Option<Value>,
    fallback: Option<Value>,
    /// The lists and objects being written, which their writers keep alive.
    stack: Vec<u64>,
    /// The likes of objects that are known to be written by their fields: reading `method` finds nothing, and they are
    /// no functions. Only the program can change that, as it can what is known of lists.
    likes: [(u64, u64, u32); KEPT_SHAPES],
    next: usize,
    lists: bool,
    /// How often the program can have run.
    turns: usize,
    /// The length of the separator that is before each spelled name, which members on one line have.
    lead: usize,
    /// How names are spelled, see [`Spelled::form`], and those that the shapes keep in another form.
    form: u64,
    names: Vec<(Rc<Shape>, Rc<Spelled>)>,
}

/// A number for the way to write names between `item` and `colon`, zero when these are long.
fn form(units: u32, ascii_only: bool, item: &str, colon: &str) -> u64 {
    if item.len() + colon.len() > 5 { return 0; }
    let around = item.bytes().chain(colon.bytes()).fold(0, |n, b| n << 8 | u64::from(b));
    around << 24 | (item.len() as u64) << 16 | (colon.len() as u64) << 8 | u64::from(units) << 2 | u64::from(ascii_only) << 1 | 1
}

/// How far the members of an object or the elements of a list are written.
#[derive(Default)]
struct Progress { at: usize, any: bool }

/// What [`Writer::plain`] did with a value.
enum Plain { Written, Skipped, Left }

fn spaces(n: f64) -> String {
    if n >= 1.0 { " ".repeat(n.min(65536.0) as usize) } else { String::new() }
}

impl Writer<'_> {
    fn has(&self, flag: u32) -> bool { self.flags & flag != 0 }

    /// Write a value that takes no more than its own text, without reaching the program or freeing memory. A value
    /// that is left has nothing written of it.
    fn plain(&mut self, v: &Value) -> Plain {
        let mark = self.out.len();
        if self.out.try_reserve(32).is_err() { return Plain::Left; }
        match v.tag() {
            abi::NIL | abi::HOLE if self.skips_nil => return Plain::Skipped,
            abi::NIL | abi::HOLE | abi::NULL => push_short(&mut self.out, "null"),
            abi::BOOL => push_short(&mut self.out, if v.as_bool() == Some(true) { "true" } else { "false" }),
            abi::INT | abi::INT32 => number::push_integer(&mut self.out, v.word().bits as i64),
            abi::NUM => match v.as_num().filter(|n| n.is_finite()) {
                Some(n) => number::push_number(&mut self.out, n, self.ctx.rules().format()),
                None => return Plain::Left,
            },
            abi::SHORT => match Short::of(v.word()).as_ref().and_then(Short::str) {
                Some(s) => json::quote_into(&mut self.out, s, &self.quote),
                None => return Plain::Left,
            },
            abi::TEXT if v.word().aux & abi::TEXT_SYMBOL == 0 => {
                let (out, quote) = (&mut self.out, &self.quote);
                let written = v.with_text(|t| {
                    if !t.buffer.try_flatten() || out.try_reserve(t.bytes().len().saturating_add(2)).is_err() { return false; }
                    text_str(t).map(|s| json::quote_into(out, s, quote)).is_some()
                });
                if written != Some(true) { return Plain::Left; }
            }
            _ => return Plain::Left,
        }
        if self.out.len() > self.budget {
            self.out.truncate(mark);
            return Plain::Left;
        }
        Plain::Written
    }

    fn check(&self) -> Res<()> {
        if self.out.len() > self.budget { self.ctx.oversized("string length") } else { Ok(()) }
    }

    fn put(&mut self, s: &str) -> Res<()> {
        append(self.ctx, &mut self.out, s)?;
        self.check()
    }

    fn quoted(&mut self, s: &str) -> Res<()> {
        self.ctx.try_storage(|| self.out.try_reserve(s.len().saturating_add(2)).ok())?;
        json::quote_into(&mut self.out, s, &self.quote);
        self.check()
    }

    /// Append the text `v`, quoted.
    fn quoted_text(&mut self, v: &Value) -> Res<()> {
        if let Some(short) = Short::of(v.word()) {
            return match short.str() {
                Some(s) => self.quoted(s),
                None => self.ctx.raise(ENCODING),
            };
        }
        let Some(text) = self.ctx.text_of(v) else { return self.ctx.raise(TYPE) };
        let Some(s) = text_str(&text) else { return self.ctx.raise(ENCODING) };
        self.quoted(s)
    }

    /// Whether `value` is known to be written by its elements or fields.
    fn ordinary(&mut self, value: &Value) -> bool {
        if self.lists && self.ctx.t_only_elements(value) { return true; }
        let Some(method) = &self.method else { return false };
        if self.ctx.t_ordinary_entries(value, method) { return true; }
        let Some(like) = self.ctx.t_likeness(value) else { return false };
        if self.likes.contains(&like) { return true; }
        let ordinary = self.ctx.t_ordinary(like, method);
        if ordinary {
            self.likes[self.next % KEPT_SHAPES] = like;
            self.next += 1;
        }
        ordinary
    }

    /// The program runs, which can change what is known of its lists and objects.
    fn forget(&mut self) {
        self.turns += 1;
        self.lists = false;
        self.likes = Default::default();
    }

    /// The method that gives what to write for the table `value`, when it has one.
    fn converts(&mut self, value: &Value) -> Res<Option<Value>> {
        let Some(name) = self.method.clone() else { return Ok(None) };
        let kind = value.table_kind();
        if kind.is_none() && !self.ctx.is_big(value) { return Ok(None); }
        let found = self.ctx.lookup(value, &name)?;
        self.forget();
        if found.is_none() {
            if self.ctx.t_only_elements(value) {
                self.lists = self.ctx.t_lists_lack(&name);
            } else if kind == Some(abi::OBJECT) {
                self.ctx.t_keep_ordinary(value, &name);
            }
        }
        Ok(found.filter(|f| self.ctx.is_callable(f)))
    }

    /// Write what comes before an element or member after another one, and before the first or the end. None when
    /// there is no room for it.
    #[inline]
    fn separate(&mut self, after: bool, level: usize) -> Option<()> {
        let item: &str = if after { &self.item } else { "" };
        self.out.try_reserve(item.len().saturating_add(32)).ok()?;
        push_short(&mut self.out, item);
        if self.indent.is_empty() { Some(()) } else { self.line(level) }
    }

    fn line(&mut self, level: usize) -> Option<()> {
        self.out.try_reserve(self.indent.len().saturating_mul(level).saturating_add(17)).ok()?;
        self.out.push('\n');
        for _ in 0..level { push_short(&mut self.out, &self.indent); }
        Some(())
    }

    fn next(&mut self, after: bool, level: usize) -> Res<()> {
        let mark = self.out.len();
        self.ctx.try_storage(|| {
            self.out.truncate(mark);
            self.separate(after, level)
        })?;
        self.check()
    }

    fn enter(&mut self, value: &Value) -> Res<()> {
        let own = value.word().bits;
        if self.stack.contains(&own) {
            return self.ctx.raise(if self.has(abi::JSON_CYCLE_IS_TYPE_ERROR) { TYPE } else { abi::DOMAIN });
        }
        if self.stack.len() >= MAX_DEPTH as usize { return self.ctx.raise(abi::STACK_LIMIT); }
        self.ctx.push(&mut self.stack, own)
    }

    fn leave(&mut self) { self.stack.pop(); }

    /// Only a conversion method or replacer receives the key. In particular a
    /// configured method name alone need not turn every array index into text.
    fn write(&mut self, holder: &Value, key: impl FnOnce(&Context) -> Res<Value>, mut value: Value, level: usize) -> Res<bool> {
        let ordinary = value.tag() == abi::REF && self.ordinary(&value);
        let method = if ordinary || !abi::compound(value.tag()) { None } else { self.converts(&value)? };
        if method.is_some() || self.replacer.is_some() {
            self.forget();
            let shown = key(self.ctx)?;
            if let Some(f) = method {
                value = call_on(self.ctx, &f, &value, core::slice::from_ref(&shown))?;
            }
            if let Some(f) = &self.replacer {
                value = call_on(self.ctx, f, holder, &[shown, value])?;
            }
        } else if ordinary {
            return self.compound(value, level);
        }
        self.emit(value, level)
    }

    fn emit(&mut self, value: Value, level: usize) -> Res<bool> {
        match value.tag() {
            abi::NIL | abi::HOLE if self.skips_nil => return Ok(false),
            abi::NIL | abi::HOLE | abi::NULL => self.put("null")?,
            abi::BOOL => self.put(if value.as_bool() == Some(true) { "true" } else { "false" })?,
            abi::INT | abi::INT32 => {
                self.room()?;
                number::push_integer(&mut self.out, value.word().bits as i64);
                self.check()?;
            }
            abi::NUM | abi::FLOAT32 => self.number(value.as_num().unwrap_or(f64::NAN))?,
            abi::NATIVE => return self.unsupported(value, level),
            _ => return self.reference(value, level),
        }
        Ok(true)
    }

    /// Room for a number.
    fn room(&mut self) -> Res<()> {
        self.ctx.try_storage(|| self.out.try_reserve(32).ok())?;
        Ok(())
    }

    fn number(&mut self, n: f64) -> Res<()> {
        if n.is_finite() {
            self.room()?;
            number::push_number(&mut self.out, n, self.ctx.rules().format());
            return self.check();
        }
        if self.has(abi::JSON_NAN_ERRORS) { return self.ctx.raise(abi::DOMAIN); }
        if !self.has(abi::JSON_NAN_CONSTANTS) { return self.put("null"); }
        self.put(if n.is_nan() { "NaN" } else if n > 0.0 { "Infinity" } else { "-Infinity" })
    }

    fn reference(&mut self, value: Value, level: usize) -> Res<bool> {
        if value.is_text() {
            if value.word().aux & abi::TEXT_SYMBOL != 0 && value.tag() == abi::TEXT { return self.unsupported(value, level); }
            self.quoted_text(&value)?;
            return Ok(true);
        }
        if self.ctx.is_big(&value) {
            if self.ctx.rules().has(Rules::DISTINCT_BIGINTS) { return self.ctx.raise(TYPE); }
            let digits = self.ctx.display(&value, false)?;
            self.put(&digits)?;
            return Ok(true);
        }
        if self.ctx.is_callable(&value) { return self.unsupported(value, level); }
        self.compound(value, level)
    }

    fn compound(&mut self, value: Value, level: usize) -> Res<bool> {
        match value.table_kind() {
            Some(abi::LIST | abi::TUPLE) => self.array(&value, level)?,
            Some(abi::OBJECT) if self.has(abi::JSON_OBJECTS_AS_OBJECTS) => self.object(&value, level)?,
            Some(abi::MAP) if self.has(abi::JSON_MAPS_AS_OBJECTS) => self.object(&value, level)?,
            _ if self.has(abi::JSON_OPAQUE_AS_EMPTY) && value.handle().is_some() => self.put("{}")?,
            _ => return self.unsupported(value, level),
        }
        Ok(true)
    }

    fn unsupported(&mut self, value: Value, level: usize) -> Res<bool> {
        if let Some(f) = self.fallback.clone() {
            self.enter(&value)?;
            self.forget();
            let replaced = call_with(self.ctx, &f, core::slice::from_ref(&value))?;
            let wrote = self.emit(replaced, level)?;
            self.leave();
            return Ok(wrote);
        }
        if self.has(abi::JSON_UNSUPPORTED_ERRORS) { return self.ctx.raise(TYPE); }
        Ok(false)
    }

    fn array(&mut self, value: &Value, level: usize) -> Res<()> {
        self.enter(value)?;
        let ctx = self.ctx;
        let own = if is_keyed(ctx, value) { None } else { read_items(value, <[Value]>::len) };
        let items = if own.is_some() { Vec::new() } else { snapshot(ctx, value)? };
        let count = own.unwrap_or(items.len());
        self.put("[")?;
        let mut i = 0;
        while i < count {
            if own.is_some() && self.replacer.is_none() {
                let mut done = Progress { at: i, any: i != 0 };
                read_items(value, |items| self.run(items.get(..count).unwrap_or(items), None, &mut done, level + 1));
                i = done.at;
                if i == count { break; }
            }
            self.next(i != 0, level + 1)?;
            let item = match own {
                Some(_) => read_items(value, |items| items.get(i).filter(|v| v.tag() != abi::HOLE).cloned()).flatten(),
                None => items.get(i).cloned(),
            };
            if !self.write(value, |ctx| index_name(ctx, i), item.unwrap_or(Value::NIL), level + 1)? { self.put("null")?; }
            i += 1;
        }
        if count != 0 { self.next(false, level)?; }
        self.put("]")?;
        self.leave();
        Ok(())
    }

    /// Write the elements of a list, or the members of an object with these fields, up to the first whose value is not
    /// plain. That neither reaches the program nor frees memory.
    fn run(&mut self, values: &[Value], names: Option<&Spelled>, done: &mut Progress, level: usize) {
        while let Some(v) = values.get(done.at) {
            let mark = self.out.len();
            let before = match names {
                // A member that is gone can be inherited.
                Some(names) => if v.tag() == abi::HOLE { None } else { self.name(names, done, level) },
                None => self.separate(done.any, level),
            };
            match before.map_or(Plain::Left, |()| self.plain(v)) {
                Plain::Written => done.any = true,
                Plain::Skipped if names.is_some() => self.out.truncate(mark),
                Plain::Skipped => {
                    self.out.push_str("null");
                    done.any = true;
                }
                Plain::Left => return self.out.truncate(mark),
            }
            done.at += 1;
        }
    }

    /// Write what comes before the value of the next member. None when there is no room for it.
    #[inline]
    fn name(&mut self, names: &Spelled, done: &Progress, level: usize) -> Option<()> {
        if !self.indent.is_empty() { self.separate(done.any, level)?; }
        let from = if done.at == 0 { 0 } else { names.ends[done.at - 1] } + if done.any { 0 } else { self.lead };
        let key = &names.text[from..names.ends[done.at]];
        self.out.try_reserve(key.len().saturating_add(16)).ok()?;
        push_short(&mut self.out, key);
        Some(())
    }

    fn key_text(&self, key: &Value) -> Res<Option<String>> {
        let text = match key.tag() {
            abi::BOOL => String::from(if key.as_bool() == Some(true) { "true" } else { "false" }),
            abi::NIL | abi::NULL | abi::HOLE => String::from("null"),
            abi::INT | abi::INT32 | abi::NUM | abi::FLOAT32 => self.ctx.display(key, false)?,
            _ if key.is_text() => self.ctx.display(key, false)?,
            _ if self.has(abi::JSON_SKIP_BAD_KEYS) => return Ok(None),
            _ => return self.ctx.raise(TYPE),
        };
        Ok(Some(text))
    }

    fn members(&self, value: &Value) -> Res<Vec<(String, Value)>> {
        let keys = match &self.keep {
            Some(allowed) => {
                let mut present = Vec::new();
                for k in allowed {
                    if self.ctx.contains(value, k)? { self.ctx.push(&mut present, k.clone())?; }
                }
                present
            }
            None => drain(self.ctx, &self.ctx.iterate_own(value, 1)?)?,
        };
        let mut out = Vec::new();
        reserve(self.ctx, &mut out, keys.len())?;
        for key in keys {
            if let Some(text) = self.key_text(&key)? { out.push((text, key)); }
        }
        Ok(out)
    }

    /// The names of `shape` as they are written, with what comes around them.
    fn spelled(&mut self, shape: &Rc<Shape>) -> Res<Rc<Spelled>> {
        let kept = shape.spelled.get().filter(|s| s.form == self.form && s.form != 0);
        if let Some(names) = kept.or_else(|| self.names.iter().find(|(s, _)| Rc::ptr_eq(s, shape)).map(|(_, names)| names)) {
            return Ok(names.clone());
        }
        let (mark, mut ends) = (self.out.len(), Vec::new());
        reserve(self.ctx, &mut ends, shape.names.len())?;
        for name in &shape.names {
            if self.lead != 0 { append(self.ctx, &mut self.out, &self.item)?; }
            self.quoted_text(name)?;
            append(self.ctx, &mut self.out, &self.colon)?;
            ends.push(self.out.len() - mark);
        }
        let mut text = String::new();
        append(self.ctx, &mut text, &self.out[mark..])?;
        self.out.truncate(mark);
        let names = Rc::new(Spelled { form: self.form, text, ends });
        if self.form == 0 || shape.spelled.set(names.clone()).is_err() {
            if self.names.len() == KEPT_SHAPES { self.names.remove(0); }
            self.ctx.push(&mut self.names, (shape.clone(), names.clone()))?;
        }
        Ok(names)
    }

    /// The members of an object whose names are those of `shape` in their order, each read when it is its turn.
    fn listed(&mut self, value: &Value, shape: &Rc<Shape>, level: usize) -> Res<()> {
        let names = self.spelled(shape)?;
        self.put("{")?;
        let ctx = self.ctx;
        let mut done = Progress::default();
        while done.at < names.ends.len() {
            if self.replacer.is_none() {
                ctx.t_fields(value, shape, |values| self.run(values, Some(&names), &mut done, level + 1));
                if done.at == names.ends.len() { break; }
            }
            let mark = self.out.len();
            ctx.try_storage(|| {
                self.out.truncate(mark);
                self.name(&names, &done, level + 1)
            })?;
            self.check()?;
            let key = &shape.names[done.at];
            let inner = match ctx.t_listed_at(value, shape, done.at) {
                Some(v) => v,
                None => {
                    self.forget();
                    member(ctx, value, key)?
                }
            };
            if self.write(value, |_| Ok(key.clone()), inner, level + 1)? { done.any = true; } else { self.out.truncate(mark); }
            done.at += 1;
        }
        if done.any { self.next(false, level)?; }
        self.put("}")
    }

    /// The members of an object with these fields. One is read again when the program ran after they were taken.
    fn fields(&mut self, value: &Value, fields: Vec<(Value, Value)>, level: usize) -> Res<()> {
        self.put("{")?;
        let (mut any, turns) = (false, self.turns);
        for (key, field) in fields {
            let mark = self.out.len();
            self.next(any, level + 1)?;
            self.quoted_text(&key)?;
            append(self.ctx, &mut self.out, &self.colon)?;
            let inner = if self.turns == turns {
                field
            } else {
                self.forget();
                member(self.ctx, value, &key)?
            };
            let wrote = match if self.replacer.is_none() { self.plain(&inner) } else { Plain::Left } {
                Plain::Written => true,
                Plain::Skipped => false,
                Plain::Left => self.write(value, |_| Ok(key.clone()), inner, level + 1)?,
            };
            if wrote { any = true; } else { self.out.truncate(mark); }
        }
        if any { self.next(false, level)?; }
        self.put("}")
    }

    fn object(&mut self, value: &Value, level: usize) -> Res<()> {
        self.enter(value)?;
        if self.keep.is_none() && !self.has(abi::JSON_SORT_KEYS) {
            if let Some(shape) = self.ctx.t_listed(value) {
                self.listed(value, &shape, level)?;
                self.leave();
                return Ok(());
            }
            if let Some(fields) = self.ctx.t_plain_fields(value) {
                self.fields(value, fields?, level)?;
                self.leave();
                return Ok(());
            }
        }
        let mut members = self.members(value)?;
        if self.has(abi::JSON_SORT_KEYS) {
            let units = self.units;
            members.sort_by(|a, b| order_units(units, &a.0, &b.0));
        }
        self.put("{")?;
        let mut any = false;
        for (text, key) in members {
            let mark = self.out.len();
            self.next(any, level + 1)?;
            self.quoted(&text)?;
            append(self.ctx, &mut self.out, &self.colon)?;
            self.forget();
            let inner = member(self.ctx, value, &key)?;
            let shown = |ctx: &Context| if key.is_text() { Ok(key.clone()) } else { ctx.new_spelled(&text) };
            if self.write(value, shown, inner, level + 1)? { any = true; } else { self.out.truncate(mark); }
        }
        if any { self.next(false, level)?; }
        self.put("}")?;
        self.leave();
        Ok(())
    }
}

/// The key list of a replacer: texts, and numbers as their text, without repeats.
fn allowed_keys(ctx: &Context, list: &Value) -> Res<Vec<Value>> {
    let mut out: Vec<Value> = Vec::new();
    for item in snapshot(ctx, list)? {
        let key = if item.is_text() {
            // An explicit key list bypasses own-key enumeration. Filter it once,
            // before a lookup can expose an internal slot or run its getter.
            if ctx.rules().has(Rules::TEXT_KEYS) {
                let Some(name) = ctx.text_of(&item) else { return ctx.exhausted() };
                if !super::super::table::public_name(&name) { continue; }
            }
            item
        } else if item.as_num().is_some() {
            ctx.new_spelled(&ctx.display(&item, false)?)?
        } else {
            continue;
        };
        if !out.iter().any(|k| ctx.identical(k, &key)) { ctx.push(&mut out, key)?; }
    }
    Ok(out)
}

fn stringify(ctx: &Context, args: &[Value]) -> Res<Value> {
    let rules = ctx.rules();
    let units = rules.units();
    let flags = opt_int(ctx, args, 3)?.map_or(abi::JSON_DEFAULT_WRITE, |f| f as u32);
    let clamp = flags & abi::JSON_CLAMP_INDENT != 0;
    let indent = match opt(args, 2) {
        None => String::new(),
        Some(v) if v.is_text() => {
            let s = ctx.display(v, false)?;
            if clamp { s.chars().take(10).collect() } else { s }
        }
        Some(v) => {
            let n = ctx.to_num(v)?;
            spaces(if clamp { n.min(10.0) } else { n })
        }
    };
    let (item, colon): (Cow<'static, str>, Cow<'static, str>) = match opt(args, 4) {
        Some(v) => {
            let parts = snapshot(ctx, v)?;
            let [item, colon] = parts.as_slice() else { return ctx.raise(TYPE) };
            (ctx.display(item, false)?.into(), ctx.display(colon, false)?.into())
        }
        None => (",".into(), if indent.is_empty() { ":" } else { ": " }.into()),
    };
    let (mut replacer, mut keep) = (None, None);
    if let Some(r) = opt(args, 1) {
        if r.table_kind() == Some(abi::LIST) {
            keep = Some(allowed_keys(ctx, r)?);
        } else if ctx.is_callable(r) {
            replacer = Some(r.clone());
        }
    }
    let ascii_only = flags & abi::JSON_ASCII_ONLY != 0;
    let before: &str = if indent.is_empty() { &item } else { "" };
    let mut writer = Writer {
        ctx, out: String::new(), flags, units, budget: ctx.text_budget(),
        lead: before.len(), form: form(units, ascii_only, before, &colon), names: Vec::new(),
        indent, item, colon,
        quote: Quote {
            quote: b'"',
            escapes: Escapes::Json,
            ascii_only,
            lone_surrogates: units == UTF16,
            spelling: spelling(units),
        },
        skips_nil: rules.has(Rules::DISTINCT_NULL),
        replacer, keep,
        method: opt(args, 5).filter(|m| m.is_text()).cloned(),
        fallback: opt(args, 6).filter(|f| ctx.is_callable(f)).cloned(),
        stack: Vec::new(), likes: Default::default(), next: 0, lists: false, turns: 0,
    };
    let value = arg(args, 0);
    let wrote = if writer.replacer.is_some() {
        let root = ctx.new_text("")?;
        let holder = record(ctx)?;
        ctx.raw_set(&holder, root.clone(), value.clone())?;
        writer.write(&holder, |_| Ok(root), value, 0)?
    } else {
        writer.write(&Value::NIL, |ctx| ctx.new_text(""), value, 0)?
    };
    if !wrote { return Ok(Value::NIL); }
    ctx.new_spelled(&writer.out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cmp::Ordering;

    #[test]
    fn keys_sort_by_the_unit_order_of_the_text() {
        assert_eq!(order_units(UTF16, "\u{ffff}", "\u{10000}"), Ordering::Greater);
        assert_eq!(order_units(CODE_POINTS, "\u{ffff}", "\u{10000}"), Ordering::Less);
        assert_eq!(order_units(BYTES, "a", "b"), Ordering::Less);
    }

    fn rules() -> Rules {
        Rules::new(crate::aot_abi::ZERO_BASED, UTF16, abi::NumberFormat::Shortest)
            .with(Rules::TEXT_KEYS).with(Rules::FIELDS_ARE_KEYS).with(Rules::PROTOTYPE_FIELD).with(Rules::DOUBLE_NUMBERS)
            .with(Rules::SPARSE_LISTS).with(Rules::DISTINCT_NULL)
    }

    #[test]
    fn a_replacer_list_cannot_expose_internal_names() {
        crate::managed::dynamic::image::tests::with_names(rules(), &["\0x", "visible", "\0long internal slot", "a\0b"], |ctx| {
            let object = record(ctx).unwrap();
            for i in 0..4 {
                ctx.set_field(&object, ctx.constant(i), Value::int(i64::from(i))).unwrap();
            }
            let keys = sequence(ctx, (0..4).map(|i| ctx.constant(i).clone()).collect()).unwrap();
            for list in [Value::NIL, keys] {
                let result = stringify(ctx, &[object.clone(), list]).unwrap();
                assert_eq!(ctx.display(&result, false).unwrap(), r#"{"visible":1,"a\u0000b":3}"#);
            }
        });
    }

    #[test]
    fn objects_read_alike_share_a_shape_and_others_keep_their_members() {
        crate::managed::dynamic::image::tests::with_names(rules(), &["id", "name", "longer name"], |ctx| {
            let read = |s: &str| parse(ctx, &[ctx.new_text(s).unwrap()]).unwrap();
            let write = |v: &Value| ctx.display(&stringify(ctx, core::slice::from_ref(v)).unwrap(), false).unwrap();
            let text = r#"[{"id":1,"name":"a","longer name":{"id":2.5}},{"id":3,"name":null,"longer name":{"id":-1}}]"#;
            let list = read(text);
            assert_eq!(write(&list), text);
            let items = snapshot(ctx, &list).unwrap();
            let shape = ctx.t_listed(&items[0]).unwrap();
            assert!(Rc::ptr_eq(&shape, &ctx.t_listed(&items[1]).unwrap()));
            assert_eq!(ctx.t_listed_at(&items[1], &shape, 0).unwrap().as_num(), Some(3.0));
            // Another order, a name the program does not have, and one that comes twice.
            for (from, to) in [
                (r#"{"name":1,"id":2}"#, r#"{"name":1,"id":2}"#), (r#"{"id":1,"other":2}"#, r#"{"id":1,"other":2}"#),
                (r#"{"id":1,"name":2,"id":3}"#, r#"{"id":3,"name":2}"#), ("{}", "{}"),
                (r#"{"id":1,"5":2,"1":3}"#, r#"{"1":3,"5":2,"id":1}"#),
            ] { assert_eq!(write(&read(from)), to); }
        });
    }

    #[test]
    fn each_way_to_write_names_has_its_own_spelling() {
        crate::managed::dynamic::image::tests::with_names(rules(), &["id", "é"], |ctx| {
            let object = parse(ctx, &[ctx.new_text(r#"{"id":[1,{}],"é":{"id":null}}"#).unwrap()]).unwrap();
            let write = |indent: &str, flags: u32, around: Option<[&str; 2]>| {
                let around = around.map(|a| sequence(ctx, a.iter().map(|s| ctx.new_text(s).unwrap()).collect()).unwrap());
                let args = [object.clone(), Value::NIL, ctx.new_text(indent).unwrap(), Value::int(i64::from(abi::JSON_DEFAULT_WRITE | flags)), around.unwrap_or(Value::NIL)];
                ctx.display(&stringify(ctx, &args).unwrap(), false).unwrap()
            };
            for _ in 0..2 {
                assert_eq!(write("", 0, None), r#"{"id":[1,{}],"é":{"id":null}}"#);
                assert_eq!(write("", abi::JSON_ASCII_ONLY, None), r#"{"id":[1,{}],"\u00e9":{"id":null}}"#);
                assert_eq!(write("", 0, Some([", ", ": "])), r#"{"id": [1, {}], "é": {"id": null}}"#);
                assert_eq!(write("", 0, Some([" and ", " is "])), r#"{"id" is [1 and {}] and "é" is {"id" is null}}"#);
                assert_eq!(write("-", 0, None), "{\n-\"id\": [\n--1,\n--{}\n-],\n-\"é\": {\n--\"id\": null\n-}\n}");
            }
        });
        let forms = [form(UTF16, false, ",", ":"), form(UTF16, true, ",", ":"), form(UTF16, false, "", ",:"), form(UTF16, false, ",:", ""), form(BYTES, false, ",", ":")];
        assert!(forms.iter().enumerate().all(|(i, f)| *f != 0 && !forms[..i].contains(f)));
        assert_eq!(form(UTF16, false, "long", "::"), 0);
    }

    #[test]
    fn what_one_object_showed_holds_for_its_likes_only() {
        crate::managed::dynamic::image::tests::with_names(rules(), &["convert", "a", "b"], |ctx| {
            let upper = Value::plain(Word::native(Intrinsic::TextUpper as u32));
            let made = |proto: &Value, name: u32, v: Value| {
                let object = ctx.new_object_with(abi::OBJECT, proto).unwrap();
                ctx.raw_set(&object, ctx.constant(name).clone(), v).unwrap();
                object
            };
            let write = |items: Vec<Value>| {
                let args = [sequence(ctx, items).unwrap(), Value::NIL, Value::NIL, Value::NIL, Value::NIL, ctx.constant(0).clone()];
                ctx.display(&stringify(ctx, &args).unwrap(), false).unwrap()
            };
            let (plain, converts) = (record(ctx).unwrap(), made(&Value::NIL, 0, upper.clone()));
            let list = || sequence(ctx, vec![Value::int(1)]).unwrap();
            for _ in 0..3 {
                let mut items: Vec<_> = (0..2).map(|n| made(&plain, 1, Value::int(n))).collect();
                items.extend([made(&converts, 1, Value::int(2)), list(), made(&plain, 2, list())]);
                assert_eq!(write(items), r#"[{"a":0},{"a":1},"2",[1],{"b":[1]}]"#);
            }
            // The prototype changes after its objects were met.
            ctx.raw_set(&plain, ctx.constant(0).clone(), upper).unwrap();
            assert_eq!(write(vec![made(&plain, 1, Value::int(0)), made(&Value::NIL, 1, Value::int(1))]), r#"["0",{"a":1}]"#);
        });
    }

    #[test]
    fn symbols_are_no_texts_and_integers_of_any_size_are_numbers_or_refused() {
        for (rules, big) in [(rules(), r#"[null,123456789012345678901]"#), (rules().with(Rules::DISTINCT_BIGINTS), "")] {
            crate::managed::dynamic::image::tests::with_names(rules, &["a"], |ctx| {
                let symbol = ctx.intrinsic(Intrinsic::ToSymbol, vec![ctx.new_text("\0sym1\u{1}x").unwrap()]).unwrap();
                let object = record(ctx).unwrap();
                ctx.raw_set(&object, ctx.constant(0).clone(), symbol.clone()).unwrap();
                let shown = stringify(ctx, &[sequence(ctx, vec![symbol.clone(), object]).unwrap()]).unwrap();
                assert_eq!(ctx.display(&shown, false).unwrap(), "[null,{}]");
                let digits = lumen_common::bigint::BigInt::parse_dec("123456789012345678901").unwrap();
                let list = sequence(ctx, vec![symbol, ctx.integer_value(digits).unwrap()]).unwrap();
                match stringify(ctx, &[list]) {
                    Ok(text) => assert_eq!(ctx.display(&text, false).unwrap(), big),
                    Err(_) => assert_eq!((big, ctx.pending.take()), ("", TYPE)),
                }
            });
        }
    }

    #[test]
    fn callbacks_receive_root_names_and_decimal_array_positions() {
        crate::managed::dynamic::image::tests::with_names(rules(), &["convert", "child"], |ctx| {
            let upper = Value::plain(Word::native(Intrinsic::TextUpper as u32));
            let converted = record(ctx).unwrap();
            ctx.raw_set(&converted, ctx.constant(0).clone(), upper.clone()).unwrap();
            let write = |v: &Value, replacer: &Value, flags| {
                let args = [v.clone(), replacer.clone(), Value::NIL, Value::int(i64::from(flags)), Value::NIL, ctx.constant(0).clone()];
                ctx.display(&stringify(ctx, &args).unwrap(), false).unwrap()
            };
            let flags = abi::JSON_DEFAULT_WRITE;
            assert_eq!(write(&converted, &Value::NIL, flags), "\"\"");
            assert_eq!(write(&Value::int(42), &upper, flags), "\"\"");
            let object = record(ctx).unwrap();
            ctx.raw_set(&object, ctx.constant(1).clone(), converted.clone()).unwrap();
            let mut items: Vec<_> = (0..10).map(Value::int).collect();
            items.extend([converted, object, Value::NULL]);
            let list = sequence(ctx, items).unwrap();
            for bits in [flags, flags | abi::JSON_SORT_KEYS] {
                assert_eq!(write(&list, &Value::NIL, bits), r#"[0,1,2,3,4,5,6,7,8,9,"10",{"child":"CHILD"},null]"#);
            }
        });
    }

    #[test]
    fn a_text_that_ends_early_leaves_no_members_behind() {
        crate::managed::dynamic::image::tests::with_names(rules(), &["id"], |ctx| {
            assert!(parse(ctx, &[ctx.new_text(r#"[{"id":1},{"id":{"id":2}"#).unwrap()]).is_err());
            assert_eq!(ctx.pending.take(), abi::MALFORMED);
        });
    }

    #[test]
    fn indents_are_counts_of_spaces() {
        assert_eq!(spaces(2.0), "  ");
        assert_eq!(spaces(0.5), "");
        assert_eq!(spaces(f64::NAN), "");
    }
}
