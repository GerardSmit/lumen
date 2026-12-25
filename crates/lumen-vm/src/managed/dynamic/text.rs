//! Text of the dynamic tier: display, joining, slicing, searching, formatting and the text
//! intrinsics (ids 96..=159).
//!
//! # Conventions of the intrinsics
//! The receiver is argument 0. Optional trailing arguments are absent or NIL. Offsets, lengths
//! and positions count the module's text units, and indices follow its index policy (see
//! `library::span`). A failed search yields `base - 1`: -1, or 0 for one based languages.
//! A split limit is the maximum number of pieces, or of splits with a truthy next argument. A text argument that is a number is
//! formatted first, as is any other under `Rules::CONVERTS_ARGUMENTS`. Templates take `{name.attr[index]:spec}` fields with nested `{}` in the
//! specification, and `%(name)s` and `*` in printf conversions.
use super::library::{arg, drain, gap, give, index_out, opt, opt_int, position, reserve, snapshot, span, with_sequence};
use super::number::{self, Num};
use super::*;
use crate::managed::text::{edges, units_in};
use alloc::{format, string::{String, ToString}, vec, vec::Vec};
use crate::aot_abi::dynamic::DisplayStyle;
use lumen_common::arithmetic::trunc_i32_wrapping;
use lumen_common::delphi_format::{self, Arg, Locale};
use lumen_common::fmtspec;
use lumen_common::luapat::{self, Capture, Matcher, ReplPiece};
use lumen_common::printf;
use lumen_common::search;
use lumen_common::smuggle::{self, Spelling};

const MAX_DEPTH: u32 = 32;

fn base(ctx: &Context) -> i64 {
    i64::from(ctx.rules().index() == crate::aot_abi::ONE_BASED)
}

fn unit_value(ctx: &Context, n: usize) -> Value { library::int_out(ctx, n as i64) }

/// The spelling the module gives a kind of value, or `default`.
fn spell(ctx: &Context, kind: u8, default: &str) -> Vec<u8> {
    let named = ctx.state().module.kind_names.iter().find(|(k, c)| *k == kind && *c != abi::NONE).map(|(_, c)| *c);
    named.and_then(|c| ctx.text_of(ctx.constant(c))).map_or_else(|| default.as_bytes().to_vec(), |t| t.bytes().to_vec())
}

fn alloc_text(ctx: &Context, text: Text) -> Res<Value> {
    ctx.pace(text.cost());
    Ok(Value::text(text))
}

/// A text value from valid bytes in the module's unit mode.
fn make(ctx: &Context, bytes: &[u8]) -> Res<Value> {
    let mode = ctx.rules().units();
    if bytes.len() > ctx.text_budget() { return ctx.oversized("string length"); }
    if mode != BYTES && lumen_common::utf::from_utf8(bytes).is_err() { return ctx.raise(ENCODING); }
    if let Some(v) = Value::short(mode, bytes) { return Ok(v); }
    match Text::new(mode, bytes) {
        Some(t) => alloc_text(ctx, t),
        None => ctx.exhausted(),
    }
}

fn push_cp(mode: u32, out: &mut Vec<u8>, cp: u32) {
    if mode == BYTES {
        out.push(cp as u8);
        return;
    }
    match char::from_u32(cp) {
        Some(c) if cp < smuggle::RESERVED_BASE => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        _ => {
            let mut s = String::new();
            (if mode == UTF16 { Spelling::Utf16 } else { Spelling::CodePoints }).push(&mut s, cp);
            out.extend_from_slice(s.as_bytes());
        }
    }
}

/// The code points of a text (bytes for byte text, lone surrogates as themselves).
fn cps(ctx: &Context, t: &Text) -> Res<Vec<u32>> {
    let mut out = Vec::new();
    reserve(ctx, &mut out, t.bytes().len())?;
    match t.str() {
        None => out.extend(t.bytes().iter().map(|&b| u32::from(b))),
        Some(s) if t.mode == UTF16 => out.extend(s.chars().map(|c| smuggle::smuggled(c).map_or(c as u32, u32::from))),
        Some(s) => out.extend(smuggle::code_points(s)),
    }
    Ok(out)
}

/// The units of a text: UTF-16 units, code points or bytes.
fn units_of(ctx: &Context, t: &Text) -> Res<Vec<u32>> {
    let (Some(s), UTF16) = (t.str(), t.mode) else { return cps(ctx, t) };
    let mut out = Vec::new();
    reserve(ctx, &mut out, t.bytes().len())?;
    out.extend(smuggle::utf16_units(s).into_iter().map(u32::from));
    Ok(out)
}

fn encode_units(mode: u32, units: &[u32]) -> Vec<u8> {
    if mode == UTF16 {
        let wide: Vec<u16> = units.iter().map(|&u| u as u16).collect();
        return smuggle::utf16_from_units(&wide).into_bytes();
    }
    let mut out = Vec::with_capacity(units.len());
    for &u in units { push_cp(mode, &mut out, u); }
    out
}

fn as_str(t: &Text) -> Option<&str> {
    t.str().or_else(|| core::str::from_utf8(t.bytes()).ok())
}

/// Calls `f` for every character. Bytes above ASCII are no character of any class.
fn each_char(t: &Text, mut f: impl FnMut(char)) {
    match t.str() {
        Some(s) => s.chars().for_each(f),
        None => t.bytes().iter().for_each(|&b| f(if b.is_ascii() { b as char } else { '\u{ffff}' })),
    }
}

impl Context {
    /// The text of a value, a cheap clone of its buffer, flattened so its bytes can be read.
    /// Exhausted memory while flattening is recorded and reads as no text.
    pub(super) fn text_of(&self, v: &Value) -> Option<Text> {
        let t = self.text_raw(v)?;
        if t.buffer.try_flatten() { return Some(t); }
        let _ = self.exhausted::<()>();
        None
    }

    /// As `text_of` without flattening a concatenation.
    pub(super) fn text_raw(&self, v: &Value) -> Option<Text> {
        if let Some(t) = v.with_text(Text::clone) { return Some(t); }
        match &v.payload()?.borrow().kind {
            Kind::Text(t) => Some(t.clone()),
            _ => None,
        }
    }

    /// Text from characters. A character no unit spelling holds directly is escaped as the
    /// module's mode requires.
    pub(super) fn new_text(&self, s: &str) -> Res<Value> {
        match self.rules().units() {
            BYTES => make(self, s.as_bytes()),
            mode => {
                let spelling = if mode == UTF16 { Spelling::Utf16 } else { Spelling::CodePoints };
                let spelled = spelling.try_text(s, self.text_budget());
                match spelled {
                    Some(t) => make(self, t.as_bytes()),
                    None => self.exhausted(),
                }
            }
        }
    }

    /// Text from bytes: byte text keeps them, other modes need valid UTF-8.
    pub(super) fn new_bytes(&self, b: &[u8]) -> Res<Value> {
        if self.rules().units() == BYTES { return make(self, b); }
        match core::str::from_utf8(b) {
            Ok(s) => self.new_text(s),
            Err(_) => self.raise(ENCODING),
        }
    }

    /// Text from characters already in the module's spelling, such as pieces of another text.
    pub(super) fn new_spelled(&self, s: &str) -> Res<Value> { make(self, s.as_bytes()) }

    pub(super) fn text_units(&self, v: &Value) -> usize {
        if let Some(s) = super::Short::of(v.word()) { return units_in(s.mode(), s.bytes()); }
        self.text_of(v).map_or(0, |t| t.units())
    }

    /// The units `from..to` as text, clamped. A cut through a surrogate pair keeps the half.
    pub(super) fn text_slice(&self, v: &Value, from: usize, to: usize) -> Res<Value> {
        let Some(t) = self.text_of(v) else { return self.bad_argument(1, "string", Some(v)) };
        if from == 0 && to >= t.units() { return Ok(v.clone()); }
        make(self, &t.slice(from, to))
    }

    pub(super) fn text_at(&self, v: &Value, unit: usize) -> Res<Value> {
        if unit >= self.text_units(v) { return self.raise(BOUNDS); }
        self.text_slice(v, unit, unit + 1)
    }

    /// The operands formatted and joined once. Under STRICT_CONCAT only text and numbers join
    /// directly and anything else goes through the Concat hook, from the right.
    pub(super) fn concat(&self, parts: &[Value]) -> Res<Value> {
        let strict = self.rules().has(Rules::STRICT_CONCAT);
        let direct = |v: &Value| v.is_text() || is_number(v);
        if strict && !parts.iter().all(direct) {
            let Some((last, rest)) = parts.split_last() else { return make(self, b"") };
            let mut acc = last.clone();
            for lhs in rest.iter().rev() { acc = self.concat_pair(lhs, &acc)?; }
            return Ok(acc);
        }
        if let [only] = parts {
            if only.is_text() { return Ok(only.clone()); }
        }
        if let [a, b] = parts {
            if let Some(joined) = self.lazy_join(a, b)? { return Ok(joined); }
        }
        let mut out = Vec::new();
        for p in parts {
            let piece = match self.text_of(p) {
                Some(t) => t.bytes().to_vec(),
                None => self.display_bytes(p, false)?,
            };
            reserve(self, &mut out, piece.len())?;
            out.extend_from_slice(&piece);
            if out.len() > self.text_budget() { return self.oversized("string length"); }
        }
        make(self, &out)
    }

    /// Two texts joined without revalidating them: long ones as a lazy concatenation, so a loop
    /// that appends to a text does not copy the whole of it on every step, short ones in one
    /// copy. Both are valid in the same spelling, so the join is valid unless it puts the
    /// halves of a surrogate pair side by side.
    fn lazy_join(&self, a: &Value, b: &Value) -> Res<Option<Value>> {
        let (Some(x), Some(y)) = (self.text_raw(a), self.text_raw(b)) else { return Ok(None) };
        self.join_pair(&x, &y)
    }

    /// Two texts of the module's spelling joined, or None for anything else.
    pub(super) fn join_plain(&self, a: &Value, b: &Value) -> Option<Res<Value>> {
        let mode = self.rules().units();
        if mode == UTF16 { return None; }
        if a.tag() == abi::SHORT || b.tag() == abi::SHORT {
            return with_plain_bytes(a, mode, |x| with_plain_bytes(b, mode, |y| self.join_bytes(mode, x, y))).flatten();
        }
        let plain = |w: Word| w.tag == abi::TEXT && w.aux & (abi::TEXT_MODE | abi::TEXT_SYMBOL) == mode;
        if !plain(a.word()) || !plain(b.word()) { return None; }
        // SAFETY: `a` and `b` own their texts while they are borrowed.
        let (x, y) = unsafe { (super::text_view(a.word()), super::text_view(b.word())) };
        self.join_pair(&x, &y).transpose()
    }

    fn join_bytes(&self, mode: u32, x: &[u8], y: &[u8]) -> Res<Value> {
        if x.len() + y.len() > self.text_budget() { return self.oversized("string length"); }
        if x.len() + y.len() <= abi::SHORT_BYTES {
            let mut both = [0u8; abi::SHORT_BYTES];
            both[..x.len()].copy_from_slice(x);
            both[x.len()..x.len() + y.len()].copy_from_slice(y);
            if let Some(v) = Value::short(mode, &both[..x.len() + y.len()]) { return Ok(v); }
        }
        let Some(buffer) = crate::string::StrCore::try_concat(x, y) else { return self.exhausted() };
        alloc_text(self, Text { mode, buffer, symbol: false })
    }

    fn join_pair(&self, x: &Text, y: &Text) -> Res<Option<Value>> {
        if x.mode != y.mode { return Ok(None); }
        if x.buffer.len() + y.buffer.len() > self.text_budget() { return self.oversized("string length"); }
        let bits = if x.mode == UTF16 {
            let ((x_low, x_high), (y_low, y_high)) = (edges(&x.buffer), edges(&y.buffer));
            if x_high && y_low { return Ok(None); }
            u32::from(x_low) | u32::from(y_high) << 1
        } else {
            0
        };
        let joined = crate::string::StrCore::cons_with(&x.buffer, &y.buffer, || Some(bits))
            .or_else(|| crate::string::StrCore::try_concat(x.buffer.as_bytes(), y.buffer.as_bytes()));
        let Some(buffer) = joined else { return self.exhausted() };
        alloc_text(self, Text { mode: x.mode, buffer, symbol: false }).map(Some)
    }

    fn concat_pair(&self, a: &Value, b: &Value) -> Res<Value> {
        let direct = |v: &Value| v.is_text() || is_number(v);
        if direct(a) && direct(b) { return self.concat(&[a.clone(), b.clone()]); }
        for on in [a, b] {
            if on.handle().is_none() || on.is_text() { continue; }
            if let Some(r) = self.call_hook(on, Hook::Concat, vec![a.clone(), b.clone()])? { return Ok(r); }
        }
        self.raise_with(TYPE, abi::MSG_CONCAT, alloc::vec![self.kind_name(a), self.kind_name(b)])
    }

    /// The text of a value as bytes of the module's spelling.
    pub(super) fn display_bytes(&self, v: &Value, quoted: bool) -> Res<Vec<u8>> {
        self.display_with(v, quoted, true)
    }

    fn display_with(&self, v: &Value, quoted: bool, hooks: bool) -> Res<Vec<u8>> {
        let mut show = Show {
            ctx: self, style: self.rules().display(), out: Vec::new(), seen: Vec::new(), limit: self.text_budget(), hooks,
        };
        show.show(v, quoted, 0)?;
        Ok(show.out)
    }

    /// The text of a value for an error message: the program's own text hooks never run.
    pub(super) fn display_plain(&self, v: &Value, quoted: bool) -> Res<String> {
        let bytes = self.display_with(v, quoted, false)?;
        Ok(String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
    }

    /// The text of a value. `quoted` selects the representation that reads back as a literal.
    /// Byte text that is not UTF-8 loses its invalid bytes; use `display_bytes` to keep them.
    /// The text value a value displays as, as [`Context::display`] spells it.
    pub(super) fn display_text(&self, v: &Value, quoted: bool) -> Res<Value> {
        // Numbers display in ASCII, which reads the same in every unit mode: no check needed.
        if is_number(v) {
            let mode = self.rules().units();
            let made = self.with_shown(|shown| {
                push_shown(self, v.word(), shown);
                Value::short(mode, shown.as_bytes()).map(Ok).or_else(|| Text::new(mode, shown.as_bytes()).map(Err))
            });
            return match made { Some(Ok(v)) => Ok(v), Some(Err(t)) => alloc_text(self, t), None => self.exhausted() };
        }
        let s = self.display(v, quoted)?;
        self.new_text(&s)
    }

    /// The text a library function takes an argument that is no text as, or None in a language
    /// whose functions refuse one ([`Rules::CONVERTS_ARGUMENTS`]).
    pub(super) fn argument_text(&self, v: &Value) -> Res<Option<Value>> {
        if !self.rules().has(Rules::CONVERTS_ARGUMENTS) { return Ok(None); }
        let made = self.primitive(v, "string")?;
        let v = made.as_ref().unwrap_or(v);
        if v.is_text() { Ok(Some(v.clone())) } else { self.display_text(v, false).map(Some) }
    }

    /// Run `f` with the empty buffer numbers are spelled in.
    fn with_shown<T>(&self, f: impl FnOnce(&mut String) -> T) -> T {
        let mut shown = core::mem::take(&mut *self.state().shown.borrow_mut());
        shown.clear();
        let out = f(&mut shown);
        *self.state().shown.borrow_mut() = shown;
        out
    }

    /// The texts and plain numbers of registers `first..first + count` joined into one text, as
    /// [`Context::concat`] joins them but without its copies. None when a register holds anything
    /// else, a text of another spelling or a symbol, or when the module counts UTF-16 units.
    pub(super) fn concat_quick(&self, r: &Regs, first: u32, count: u32) -> Option<Res<Value>> {
        const MOST: usize = 8;
        if count < 2 || count as usize > MOST { return None; }
        let mode = self.rules().units();
        if mode == UTF16 { return None; }
        let mut texts: [Option<core::mem::ManuallyDrop<Text>>; MOST] = [const { None }; MOST];
        let mut shorts: [Option<super::Short>; MOST] = [None; MOST];
        for i in 0..count as usize {
            let word = r.word(first + i as u32);
            if number_tag(word.tag) { continue; }
            if let Some(s) = super::Short::of(word) {
                if s.mode() != mode { return None; }
                shorts[i] = Some(s);
                continue;
            }
            if word.tag != abi::TEXT || word.aux & (abi::TEXT_MODE | abi::TEXT_SYMBOL) != mode { return None; }
            // SAFETY: the register owns its text until the result is stored.
            texts[i] = Some(unsafe { super::text_view(word) });
        }
        if let (2, Some(x), Some(y)) = (count, &texts[0], &texts[1]) {
            return self.join_pair(x, y).transpose();
        }
        Some(self.with_shown(|shown| {
            let mut ends = [0usize; MOST];
            for i in 0..count as usize {
                if texts[i].is_none() && shorts[i].is_none() { push_shown(self, r.word(first + i as u32), shown); }
                ends[i] = shown.len();
            }
            let mut slices: [&[u8]; MOST] = [&[]; MOST];
            let (mut start, mut total) = (0, 0usize);
            for i in 0..count as usize {
                slices[i] = match &texts[i] {
                    Some(t) if !t.buffer.try_flatten() => return self.exhausted(),
                    Some(t) => t.buffer.as_bytes(),
                    None => match &shorts[i] {
                        Some(s) => s.bytes(),
                        None => &shown.as_bytes()[start..ends[i]],
                    },
                };
                start = ends[i];
                total = total.saturating_add(slices[i].len());
            }
            if total > self.text_budget() { return self.oversized("string length"); }
            if total <= abi::SHORT_BYTES {
                let mut all = [0u8; abi::SHORT_BYTES];
                let mut at = 0;
                for s in &slices[..count as usize] { all[at..at + s.len()].copy_from_slice(s); at += s.len(); }
                if let Some(v) = Value::short(mode, &all[..at]) { return Ok(v); }
            }
            let Some(buffer) = crate::string::StrCore::try_concat_n(&slices[..count as usize]) else { return self.exhausted() };
            alloc_text(self, Text { mode, buffer, symbol: false })
        }))
    }

    pub(super) fn display(&self, v: &Value, quoted: bool) -> Res<String> {
        let bytes = self.display_bytes(v, quoted)?;
        Ok(String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
    }
}

fn is_number(v: &Value) -> bool { number_tag(v.tag()) }

/// Run `f` on the bytes of a text of unit mode `mode` that is no symbol, held in its word or flat in
/// its buffer. None for anything else.
fn with_plain_bytes<T>(v: &Value, mode: u32, f: impl FnOnce(&[u8]) -> T) -> Option<T> {
    let word = v.word();
    if let Some(s) = super::Short::of(word) { return (s.mode() == mode).then(|| f(s.bytes())); }
    if word.tag != abi::TEXT || word.aux & (abi::TEXT_MODE | abi::TEXT_SYMBOL) != mode { return None; }
    // SAFETY: `v` owns its text while `f` runs.
    let text = unsafe { super::text_view(word) };
    text.buffer.try_flatten().then(|| f(text.buffer.as_bytes()))
}

fn number_tag(tag: u32) -> bool { matches!(tag, abi::INT | abi::INT32 | abi::NUM | abi::FLOAT32) }

/// How a number displays, or None for anything else.
fn number_shown(ctx: &Context, v: &Value) -> Option<String> {
    let mut out = String::new();
    push_shown(ctx, v.word(), &mut out).then_some(out)
}

/// Append how the number in `word` displays. False for anything else.
fn push_shown(ctx: &Context, word: Word, out: &mut String) -> bool {
    match word.tag {
        abi::INT | abi::INT32 => number::push_integer(out, word.bits as i64),
        abi::NUM => number::push_number(out, f64::from_bits(word.bits), ctx.rules().format()),
        abi::FLOAT32 => out.push_str(&number::format_float32(f32::from_bits(word.bits as u32), ctx.rules().format())),
        _ => return false,
    }
    true
}

struct Show<'a> {
    ctx: &'a Context,
    style: DisplayStyle,
    out: Vec<u8>,
    seen: Vec<Value>,
    limit: usize,
    hooks: bool,
}

impl Show<'_> {
    fn put(&mut self, bytes: &[u8]) -> Res<()> {
        if self.out.len() + bytes.len() > self.limit || self.out.try_reserve(bytes.len()).is_err() {
            return self.ctx.oversized("string length");
        }
        self.out.extend_from_slice(bytes);
        Ok(())
    }

    fn word(&mut self, kind: u8, default: &str) -> Res<()> {
        let rules = self.ctx.rules();
        let default = match kind {
            abi::ON_TRUE if rules.has(Rules::TITLE_BOOLEANS) => "True",
            abi::ON_FALSE if rules.has(Rules::TITLE_BOOLEANS) => "False",
            abi::ON_NIL if rules.has(Rules::NIL_IS_EMPTY) => "",
            _ => default,
        };
        let s = spell(self.ctx, kind, default);
        self.put(&s)
    }

    fn show(&mut self, v: &Value, quoted: bool, depth: u32) -> Res<()> {
        match v.tag() {
            abi::NIL | abi::HOLE => self.word(abi::ON_NIL, "nil"),
            abi::NULL => self.word(abi::ON_NULL, "null"),
            abi::BOOL if v.as_bool() == Some(true) => self.word(abi::ON_TRUE, "true"),
            abi::BOOL => self.word(abi::ON_FALSE, "false"),
            abi::INT | abi::INT32 | abi::NUM | abi::FLOAT32 => self.put(number_shown(self.ctx, v).unwrap_or_default().as_bytes()),
            abi::NATIVE => {
                let mut s = spell(self.ctx, abi::ON_FUNCTION, "function");
                s.extend_from_slice(b": builtin");
                self.put(&s)
            }
            _ => self.show_ref(v, quoted, depth),
        }
    }

    fn address(v: &Value) -> String {
        format!("0x{:x}", v.word().bits)
    }

    fn show_ref(&mut self, v: &Value, quoted: bool, depth: u32) -> Res<()> {
        let ctx = self.ctx;
        if let Some(t) = ctx.text_of(v) {
            if self.hooks && !quoted && is_symbol(v) {
                let described = ctx.intrinsic(abi::Intrinsic::SymbolDescription, vec![v.clone()])?;
                let mut shown = b"Symbol(".to_vec();
                if let Some(d) = ctx.text_of(&described) { shown.extend_from_slice(d.bytes()); }
                shown.push(b')');
                return self.put(&shown);
            }
            return if quoted { self.quote(&t) } else { self.put(t.bytes()) };
        }
        #[cfg(feature = "aot-bigint")]
        if let Some(digits) = ctx.big_text(v) { return self.put(digits.as_bytes()); }
        #[cfg(feature = "aot-buffer")]
        if let Some(mutable) = ctx.bytes_mutable(v) {
            let body = ctx.with_frozen(v, |b| ctx.spell_bytes(b)).unwrap_or_default();
            let shown = if mutable { alloc::format!("bytearray({body})") } else { body };
            return self.put(shown.as_bytes());
        }
        #[cfg(feature = "aot-regex")]
        if let Some(shown) = super::library::regex::literal(ctx, v) { return self.put(&shown); }
        if depth > MAX_DEPTH { return self.put(b"..."); }
        let kind = v.table_kind();
        if self.hooks && matches!(kind, Some(abi::OBJECT | abi::CLASS | abi::VALUE | abi::MAP)) {
            let hooks: &[Hook] = if quoted && self.style != DisplayStyle::Bracketed { &[Hook::ToRepresentation] } else { &[Hook::ToText, Hook::ToRepresentation] };
            for &hook in hooks {
                if let Some(r) = ctx.call_hook(v, hook, Vec::new())? {
                    return match ctx.text_of(&r) {
                        Some(t) => self.put(t.bytes()),
                        None if hook == Hook::ToText && self.style == DisplayStyle::Plain && r.as_num().is_some() => {
                            self.show(&r, false, depth + 1)
                        }
                        None if hook == Hook::ToText && self.style == DisplayStyle::Plain => {
                            ctx.detail(abi::TYPE, "'__tostring' must return a string")
                        }
                        None => self.show(&r, false, depth + 1),
                    };
                }
            }
        }
        let literal = quoted || self.style == DisplayStyle::Literal;
        let container = literal || self.style == DisplayStyle::Bracketed;
        match kind {
            Some(k @ (abi::LIST | abi::TUPLE | abi::SET)) => {
                if !container && self.style == DisplayStyle::Plain { return self.opaque(v, "table"); }
                if !container && k == abi::SET { return self.put(b"[object Set]"); }
                self.sequence(v, k, container, depth)
            }
            Some(abi::MAP) => {
                if !container && self.style == DisplayStyle::Plain { return self.opaque(v, "table"); }
                if !container { return self.put(b"[object Map]"); }
                self.map(v, depth)
            }
            Some(_) => {
                if self.style == DisplayStyle::Plain && !quoted { return self.opaque(v, "table"); }
                if literal && kind == Some(abi::CLASS) {
                    let named = ctx.state().module.kind_names.iter().any(|(k, c)| *k == abi::NAME_CLASS && *c != abi::NONE);
                    let class = v.read_table(|t| t.name.clone()).and_then(|n| ctx.text_of(&n).map(|t| t.bytes().to_vec()));
                    if let (true, Some(class)) = (named, class) {
                        let mut s = b"<".to_vec();
                        s.extend(spell(ctx, abi::NAME_CLASS, "class"));
                        s.extend_from_slice(b" '");
                        s.extend(class);
                        s.extend_from_slice(b"'>");
                        return self.put(&s);
                    }
                }
                if literal {
                    let mut s = b"<".to_vec();
                    s.extend(spell(ctx, abi::ON_OBJECT, "object"));
                    s.extend_from_slice(format!(" at {}>", Self::address(v)).as_bytes());
                    return self.put(&s);
                }
                self.put(b"[object Object]")
            }
            None => self.other(v, literal),
        }
    }

    fn other(&mut self, v: &Value, literal: bool) -> Res<()> {
        let ctx = self.ctx;
        if let Some(index) = v.with_function(|f| f.index) {
            let name = ctx.state().module.functions.get(index as usize)
                .and_then(|f| (f.name != abi::NONE).then_some(f.name))
                .and_then(|c| ctx.text_of(ctx.constant(c)))
                .map(|t| t.bytes().to_vec()).unwrap_or_default();
            let mut s = Vec::new();
            match self.style {
                DisplayStyle::Plain => return self.opaque(v, "function"),
                DisplayStyle::Bracketed => { s.extend_from_slice(&name); }
                _ if literal => { s.extend_from_slice(b"<function "); s.extend_from_slice(&name); s.push(b'>'); }
                _ => { s.extend_from_slice(b"function "); s.extend_from_slice(&name); s.extend_from_slice(b"() { [native code] }"); }
            }
            return self.put(&s);
        }
        if receiver_kind(v) == Some(abi::ON_FIBER) { return self.opaque(v, "thread"); }
        #[cfg(feature = "aot-buffer")]
        if let Some(items) = ctx.typed_items(v) { return self.show(&items?, false, 0); }
        #[cfg(feature = "aot-buffer")]
        if receiver_kind(v) == Some(abi::ON_BUFFER) { return self.opaque(v, "buffer"); }
        self.opaque(v, "userdata")
    }

    fn opaque(&mut self, v: &Value, word: &str) -> Res<()> {
        let s = match self.style {
            DisplayStyle::Plain => format!("{word}: {}", Self::address(v)),
            DisplayStyle::Literal | DisplayStyle::Bracketed => format!("<{word} at {}>", Self::address(v)),
            DisplayStyle::Join => String::from("[object Object]"),
        };
        self.put(s.as_bytes())
    }

    fn enter(&mut self, v: &Value) -> Res<bool> {
        if self.seen.iter().any(|s| s.same(v)) { return Ok(false); }
        self.ctx.push(&mut self.seen, v.clone())?;
        Ok(true)
    }

    fn sequence(&mut self, v: &Value, kind: u32, literal: bool, depth: u32) -> Res<()> {
        let (open, close): (&[u8], &[u8]) = match kind {
            abi::TUPLE => (&b"("[..], &b")"[..]),
            abi::SET => (&b"{"[..], &b"}"[..]),
            _ => (&b"["[..], &b"]"[..]),
        };
        if !self.enter(v)? {
            return if literal { self.put(&[open, b"...", close].concat()) } else { Ok(()) };
        }
        let items = snapshot(self.ctx, v)?;
        let result = (|| {
            if !literal {
                for (i, e) in items.iter().enumerate() {
                    if i > 0 { self.put(b",")?; }
                    if !e.is_empty() { self.show(e, false, depth + 1)?; }
                }
                return Ok(());
            }
            let frozen = kind == abi::SET && v.with_table(|t| t.frozen()) == Some(true);
            let name: Option<Vec<u8>> = if frozen {
                let names = &self.ctx.state().module.kind_names;
                names.iter().find(|(k, _)| *k == abi::ON_FROZEN_SET).and_then(|(_, c)| self.ctx.text_of(self.ctx.constant(*c))).map(|t| t.bytes().to_vec())
            } else {
                None
            };
            if kind == abi::SET && items.is_empty() {
                return match name { Some(n) => { self.put(&n)?; self.put(b"()") } None => self.put(b"set()") };
            }
            if let Some(n) = &name { self.put(n)?; self.put(b"(")?; }
            self.put(open)?;
            for (i, e) in items.iter().enumerate() {
                if i > 0 { self.put(b", ")?; }
                self.show(e, true, depth + 1)?;
            }
            if kind == abi::TUPLE && items.len() == 1 { self.put(b",")?; }
            self.put(close)?;
            if name.is_some() { self.put(b")")?; }
            Ok(())
        })();
        self.seen.pop();
        result
    }

    fn map(&mut self, v: &Value, depth: u32) -> Res<()> {
        if !self.enter(v)? { return self.put(b"{...}"); }
        let ctx = self.ctx;
        let result = (|| {
            let iterator = ctx.iterate(v, 1)?;
            let keys = drain(ctx, &iterator)?;
            if keys.is_empty() && self.style == DisplayStyle::Bracketed { return self.put(b"{  }"); }
            self.put(if self.style == DisplayStyle::Bracketed { &b"{ "[..] } else { &b"{"[..] })?;
            for (i, k) in keys.iter().enumerate() {
                if i > 0 { self.put(b", ")?; }
                self.show(k, true, depth + 1)?;
                self.put(b": ")?;
                let value = ctx.raw_get(v, k)?.unwrap_or(Value::NIL);
                self.show(&value, true, depth + 1)?;
            }
            self.put(if self.style == DisplayStyle::Bracketed { &b" }"[..] } else { &b"}"[..] })
        })();
        self.seen.pop();
        result
    }

    fn quote(&mut self, t: &Text) -> Res<()> {
        let literal = self.style == DisplayStyle::Literal;
        let units = cps(self.ctx, t)?;
        if t.symbol && self.style == DisplayStyle::Bracketed { self.put(b"&")?; }
        let quote = if literal && units.contains(&0x27) && !units.contains(&0x22) { b'"' } else if literal { b'\'' } else { b'"' };
        let mode = t.mode;
        let mut out = vec![quote];
        for &c in &units {
            match c {
                c if c == u32::from(quote) || c == 0x5c => { out.push(b'\\'); out.push(c as u8); }
                0x0a => out.extend_from_slice(b"\\n"),
                0x0d => out.extend_from_slice(b"\\r"),
                0x09 => out.extend_from_slice(b"\\t"),
                c if c < 0x20 || c == 0x7f || (0x80..0xa0).contains(&c) || (mode == BYTES && c >= 0x80) => {
                    let escaped = if literal || mode == BYTES { format!("\\x{c:02x}") } else { format!("\\u{c:04x}") };
                    out.extend_from_slice(escaped.as_bytes());
                }
                0xd800..=0xdfff => out.extend_from_slice(format!("\\u{c:04x}").as_bytes()),
                c => push_cp(mode, &mut out, c),
            }
        }
        out.push(quote);
        self.put(&out)
    }
}

service! {
    fn lumen_d1_format(ctx, r, a, b, c, imm) {
        let v = r.get(b);
        let quoted = imm != 0;
        let spec = if c != 0 { Some(r.get(c)).filter(|s| !s.is_nil()) } else { None };
        if let Some(done) = format_by_role(ctx, &v, spec.as_ref())? {
            r.set(a, done);
            return Ok(());
        }
        let text = match spec {
            None if !quoted && v.is_text() => v,
            None => make(ctx, &ctx.display_bytes(&v, quoted)?)?,
            Some(s) => make(ctx, &format_one(ctx, &v, quoted, &ctx.display(&s, false)?)?)?,
        };
        r.set(a, text);
        Ok(())
    }
}

/// The text an object makes of itself through its `Format` role.
fn format_by_role(ctx: &Context, v: &Value, spec: Option<&Value>) -> Res<Option<Value>> {
    if v.table_kind() != Some(abi::OBJECT) { return Ok(None); }
    let Some(role) = ctx.hook(v, Hook::Format) else { return Ok(None) };
    let spec = match spec { Some(s) => s.clone(), None => ctx.new_text("")? };
    ctx.call_value(&role, vec![v.clone(), spec]).map(Some)
}

/// `v` under the format specification `spec`, as bytes of the module's spelling.
fn format_one(ctx: &Context, v: &Value, quoted: bool, spec: &str) -> Res<Vec<u8>> {
    if v.table_kind() == Some(abi::OBJECT) && ctx.hook(v, Hook::Format).is_some() {
        let spec = ctx.new_text(spec)?;
        if let Some(done) = format_by_role(ctx, v, Some(&spec))? { return ctx.display_bytes(&done, false); }
    }
    if spec.is_empty() { return ctx.display_bytes(v, quoted); }
    let Ok(parsed) = fmtspec::parse(spec) else { return ctx.raise(abi::MALFORMED) };
    let format = ctx.rules().format();
    let formatted = match v.tag() {
        abi::INT | abi::INT32 => number::format_spec_number(Num::Int(v.word().bits as i64), &parsed, format),
        abi::NUM | abi::FLOAT32 => number::format_spec_number(Num::Float(v.as_num().unwrap_or(f64::NAN)), &parsed, format),
        abi::BOOL => number::format_spec_number(Num::Int(i64::from(v.as_bool() == Some(true))), &parsed, format),
        #[cfg(feature = "aot-bigint")]
        _ if ctx.is_big(v) => match ctx.big_value(v) {
            Some(n) => number::format_big_spec(&n, &parsed, format),
            None => None,
        },
        _ => {
            let shown = if quoted { Some(ctx.display_bytes(v, true)?) } else { ctx.text_of(v).map(|t| t.bytes().to_vec()) };
            let Some(shown) = shown else {
                return ctx.detail(TYPE, &alloc::format!("unsupported format string passed to {}.__format__", ctx.kind_name(v)));
            };
            core::str::from_utf8(&shown).ok().and_then(|s| number::format_spec_text(s, &parsed))
        }
    };
    match formatted {
        Some(s) => Ok(s.into_bytes()),
        None => ctx.raise(abi::MALFORMED),
    }
}

pub(super) fn to_symbol(ctx: &Context, args: &[Value]) -> Res<Value> {
    let mut t = text_arg(ctx, args, 0)?;
    t.symbol = true;
    alloc_text(ctx, t)
}

/// Whether the value is a symbol.
pub(super) fn is_symbol(v: &Value) -> bool {
    if v.tag() == abi::TEXT { return v.word().aux & abi::TEXT_SYMBOL != 0; }
    v.payload().is_some_and(|p| matches!(&p.borrow().kind, Kind::Text(t) if t.symbol))
}

fn text_arg(ctx: &Context, args: &[Value], i: usize) -> Res<Text> {
    let v = arg(args, i);
    if let Some(t) = ctx.text_of(&v) { return Ok(t); }
    if !is_number(&v) {
        let Some(shown) = ctx.argument_text(&v)? else { return ctx.bad_argument(i + 1, "string", args.get(i)) };
        return ctx.text_of(&shown).map_or_else(|| ctx.exhausted(), Ok);
    }
    let bytes = ctx.display_bytes(&v, false)?;
    match Text::new(ctx.rules().units(), &bytes) {
        Some(t) => Ok(t),
        None => ctx.exhausted(),
    }
}

/// The text searched for. A regular expression is none, also where other arguments convert.
fn needle_arg(ctx: &Context, args: &[Value]) -> Res<Text> {
    let v = arg(args, 1);
    if receiver_kind(&v) == Some(abi::ON_REGEX) { return ctx.bad_argument(2, "string", Some(&v)); }
    text_arg(ctx, args, 1)
}

fn opt_text(ctx: &Context, args: &[Value], i: usize) -> Res<Option<Text>> {
    if opt(args, i).is_none() { return Ok(None); }
    text_arg(ctx, args, i).map(Some)
}

fn flag(ctx: &Context, args: &[Value], i: usize) -> Res<bool> {
    match opt(args, i) {
        Some(v) => ctx.truthy(v),
        None => Ok(false),
    }
}

fn list(ctx: &Context, items: Vec<Value>) -> Res<Value> {
    ctx.new_list(abi::LIST, items)
}

/// A new text from several pieces. Their join is checked against the budget first.
fn joined(ctx: &Context, pieces: &[&[u8]]) -> Res<Value> {
    let total: usize = pieces.iter().map(|p| p.len()).sum();
    if total > ctx.text_budget() { return ctx.oversized("string length"); }
    let mut out = Vec::new();
    reserve(ctx, &mut out, total)?;
    for p in pieces { out.extend_from_slice(p); }
    make(ctx, &out)
}

fn absent(ctx: &Context) -> Value {
    Value::int(base(ctx) - 1)
}

/// Units `first` through `last` inclusive, one based when the module is.
fn inclusive(ctx: &Context, len: usize, first: Option<i64>, last: Option<i64>) -> (usize, usize) {
    let n = len as i64;
    let b = base(ctx);
    let start = match first { None => 0, Some(i) if i < 0 => n + i, Some(i) => i - b };
    let end = match last { None => n - 1, Some(i) if i < 0 => n + i, Some(i) => i - b };
    let start = start.max(0);
    let end = end.min(n - 1);
    if start > end { (0, 0) } else { (start as usize, end as usize + 1) }
}

pub(super) fn text_intrinsic(ctx: &Context, id: Intrinsic, args: &[Value]) -> Option<Res<Value>> {
    use Intrinsic as I;
    Some(match id {
        I::TextUnitAt => unit_at(ctx, args),
        I::TextAt => char_at(ctx, args),
        I::TextFromUnits => from_units(ctx, args),
        I::TextSlice => slice(ctx, args),
        I::TextBetween => between(ctx, args),
        I::TextCharAt => char_or_empty(ctx, args),
        I::TextSliceInclusive => slice_inclusive(ctx, args),
        I::TextSubstring => substring(ctx, args),
        I::TextFind => find(ctx, args, false),
        I::TextFindLast => find(ctx, args, true),
        I::TextContains => with_needle(ctx, args, |h, n| search::find(h, n).is_some()),
        I::TextStartsWith => edge(ctx, args, true),
        I::TextEndsWith => edge(ctx, args, false),
        I::TextSplit => split(ctx, args),
        I::TextSplitMax => {
            let by_splits = [arg(args, 0), arg(args, 1), arg(args, 2), Value::bool(true)];
            split(ctx, &by_splits)
        }
        I::TextSplitWhitespace => split_whitespace(ctx, args),
        I::TextSplitLines => split_lines(ctx, args),
        I::TextJoin => join(ctx, args),
        I::TextReplace => replace(ctx, args, false),
        I::TextReplaceFirst => replace(ctx, args, true),
        I::TextUpper => map_case(ctx, args, true),
        I::TextLower => map_case(ctx, args, false),
        I::TextCapitalize => capitalize(ctx, args),
        I::TextTrim => trim(ctx, args, true, true),
        I::TextTrimStart => trim(ctx, args, true, false),
        I::TextTrimEnd => trim(ctx, args, false, true),
        I::TextTrimPrefix => trim_edge(ctx, args, true),
        I::TextTrimSuffix => trim_edge(ctx, args, false),
        I::TextRepeat => repeat(ctx, args),
        I::TextPadStart => pad(ctx, args, true, false),
        I::TextPadEnd => pad(ctx, args, false, false),
        I::TextCenter => pad(ctx, args, false, true),
        I::TextReverse => reverse(ctx, args),
        I::TextCompare => compare(ctx, args),
        I::TextDifference => difference(ctx, args),
        I::TextCount => count(ctx, args),
        I::TextIsDigit => classify(ctx, args, Class::Digit),
        I::TextIsAlpha => classify(ctx, args, Class::Alpha),
        I::TextIsSpace => classify(ctx, args, Class::Space),
        I::TextIsUpper => classify(ctx, args, Class::Upper),
        I::TextIsLower => classify(ctx, args, Class::Lower),
        I::TextCodePointAt => code_point_at(ctx, args),
        I::TextInsert => insert(ctx, args),
        I::TextRemove => remove(ctx, args),
        I::TextPartition => partition(ctx, args),
        I::TextFormatBraces => format_braces(ctx, args),
        I::TextFormatPercent => format_percent(ctx, args),
        I::TextPatternFind => pattern_find(ctx, args, true),
        I::TextPatternMatch => pattern_find(ctx, args, false),
        I::TextPatternIterate => pattern_iterate(ctx, args),
        I::TextPatternReplace => pattern_replace(ctx, args),
        I::NumberToFixed => to_fixed(ctx, args),
        I::NumberToExponential => to_exponential(ctx, args),
        I::NumberToPrecision => to_precision(ctx, args),
        I::ToSymbol => to_symbol(ctx, args),
        I::TypeLabelClassName => {
            let class = arg(args, 0).read_table(|t| t.name.clone()).unwrap_or(Value::NIL);
            let name = class.read_table(|t| t.name.clone()).unwrap_or(Value::NIL);
            if name.is_nil() { ctx.new_text("") } else { Ok(name) }
        }
        I::NumberToRadix => to_radix(ctx, args),
        I::ParseInteger => parse_integer(ctx, args),
        I::ParseNumber => parse_number(ctx, args),
        _ => return None,
    })
}

/// Borrow one unit without constructing a buffer for short text. A cold ASCII
/// hint or lazy concatenation goes through unit_at, including fallible flattening.
pub(super) fn flat_unit_at(ctx: &Context, on: &Value, index: i64) -> Option<Value> {
    let mode = ctx.rules().units();
    let read = |bytes: &[u8]| position(ctx, index, bytes.len()).map(|i| unit_value(ctx, bytes[i] as usize));
    if let Some(s) = Short::of(on.word()) {
        if s.mode() != mode || mode != BYTES && !s.bytes().is_ascii() { return None; }
        return read(s.bytes());
    }
    on.with_text(|t| {
        if t.symbol || t.mode != mode || t.buffer.is_cons() || mode != BYTES && !t.buffer.ascii_hint() { return None; }
        read(t.bytes())
    })?
}

fn unit_at(ctx: &Context, args: &[Value]) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let first = opt_int(ctx, args, 1)?;
    let single = ctx.rules().has(Rules::SINGLE_TEXT_UNIT);
    if !single && opt(args, 2).is_some() {
        let last = opt_int(ctx, args, 2)?;
        let (from, to) = inclusive(ctx, t.units(), first, last);
        let mut values = Vec::new();
        reserve(ctx, &mut values, to - from)?;
        values.extend((from..to).map(|i| unit_value(ctx, t.at(i) as usize)));
        return give(ctx, values);
    }
    let i = first.unwrap_or(base(ctx));
    match position(ctx, i, t.units()) {
        Some(p) => Ok(unit_value(ctx, t.at(p) as usize)),
        None if single => Ok(Value::num(f64::NAN)),
        None => Ok(Value::NIL),
    }
}

fn char_at(ctx: &Context, args: &[Value]) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let mut i = opt_int(ctx, args, 1)?.unwrap_or(base(ctx));
    if i < 0 && ctx.rules().has(Rules::RANGES_FROM_END) { i += t.units() as i64; }
    match position(ctx, i, t.units()) {
        Some(p) => make(ctx, &t.slice(p, p + 1)),
        None => Ok(Value::NIL),
    }
}

fn from_units(ctx: &Context, args: &[Value]) -> Res<Value> {
    let mode = ctx.rules().units();
    let limit: i64 = match mode { BYTES => 0xff, UTF16 => 0xffff, _ => 0x10ffff };
    let mut units = Vec::new();
    reserve(ctx, &mut units, args.len())?;
    // Where every number coerces to an integer, a unit is its low 16 bits.
    let wraps = mode == UTF16 && ctx.rules().has(Rules::COERCES_TO_NUMBER);
    for a in args {
        let made = ctx.primitive(a, "number")?;
        let a = made.as_ref().unwrap_or(a);
        let n = ctx.to_int(a)?;
        if (0..=limit).contains(&n) { units.push(n as u32); }
        else if wraps { units.push(trunc_i32_wrapping(ctx.to_num(a)?) as u32 & 0xffff); }
        else { return ctx.raise(BOUNDS); }
    }
    make(ctx, &encode_units(mode, &units))
}

fn slice(ctx: &Context, args: &[Value]) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let (from, to) = span(ctx, t.units(), opt_int(ctx, args, 1)?, opt_int(ctx, args, 2)?);
    make(ctx, &t.slice(from, to))
}

fn between(ctx: &Context, args: &[Value]) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let len = t.units() as i64;
    let a = opt_int(ctx, args, 1)?.unwrap_or(0).clamp(0, len);
    let b = opt_int(ctx, args, 2)?.unwrap_or(len).clamp(0, len);
    make(ctx, &t.slice(a.min(b) as usize, a.max(b) as usize))
}

fn char_or_empty(ctx: &Context, args: &[Value]) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let i = opt_int(ctx, args, 1)?.unwrap_or(0);
    match usize::try_from(i).ok().filter(|&p| p < t.units()) {
        Some(p) => make(ctx, &t.slice(p, p + 1)),
        None => make(ctx, b""),
    }
}

fn slice_inclusive(ctx: &Context, args: &[Value]) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let (from, to) = inclusive(ctx, t.units(), opt_int(ctx, args, 1)?, opt_int(ctx, args, 2)?);
    make(ctx, &t.slice(from, to))
}

fn substring(ctx: &Context, args: &[Value]) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let len = t.units();
    let start = (opt_int(ctx, args, 1)?.unwrap_or(base(ctx)) - base(ctx)).clamp(0, len as i64) as usize;
    let end = match opt_int(ctx, args, 2)? {
        Some(n) if n <= 0 => start,
        Some(n) => start.saturating_add(usize::try_from(n).unwrap_or(usize::MAX)).min(len),
        None => len,
    };
    make(ctx, &t.slice(start, end))
}

fn with_needle(ctx: &Context, args: &[Value], f: impl Fn(&[u8], &[u8]) -> bool) -> Res<Value> {
    let (h, n) = (text_arg(ctx, args, 0)?, needle_arg(ctx, args)?);
    Ok(Value::bool(f(h.bytes(), n.bytes())))
}

fn find(ctx: &Context, args: &[Value], last: bool) -> Res<Value> {
    let (h, n) = (text_arg(ctx, args, 0)?, text_arg(ctx, args, 1)?);
    let start = opt_int(ctx, args, 2)?;
    let found = if last {
        let from = match start { Some(i) => h.locate(gap(ctx, h.units(), i)).0, None => h.bytes().len() };
        search::rfind_upto(h.bytes(), n.bytes(), from)
    } else {
        let from = match start { Some(i) => h.locate(gap(ctx, h.units(), i)).0, None => 0 };
        search::find_from(h.bytes(), n.bytes(), from)
    };
    Ok(match found {
        Some(byte) => index_out(ctx, h.unit_of_byte(byte)),
        None => absent(ctx),
    })
}

fn edge(ctx: &Context, args: &[Value], front: bool) -> Res<Value> {
    let h = text_arg(ctx, args, 0)?;
    let len = h.units();
    let at = opt_int(ctx, args, 2)?;
    let bytes = h.bytes();
    let window = if front {
        let from = match at { Some(i) => h.locate(gap(ctx, len, i)).0, None => 0 };
        &bytes[from..]
    } else {
        let to = match at { Some(i) => h.locate(gap(ctx, len, i)).0, None => bytes.len() };
        &bytes[..to]
    };
    let matches = |n: &[u8]| if front { window.starts_with(n) } else { window.ends_with(n) };
    let wanted = arg(args, 1);
    if wanted.table_kind() == Some(abi::TUPLE) {
        for item in ctx.collect(&wanted)? {
            let one = text_arg(ctx, core::slice::from_ref(&item), 0)?;
            if matches(one.bytes()) { return Ok(Value::bool(true)); }
        }
        return Ok(Value::bool(false));
    }
    let n = needle_arg(ctx, args)?;
    Ok(Value::bool(matches(n.bytes())))
}

fn ranges(hay: &[u8], sep: &[u8], limit: usize, out: &mut Vec<(usize, usize)>) -> Option<()> {
    let mut start = 0;
    while out.len() + 1 < limit {
        let Some(at) = search::find_from(hay, sep, start) else { break };
        out.try_reserve(1).ok()?;
        out.push((start, at));
        start = at + sep.len();
    }
    out.try_reserve(1).ok()?;
    out.push((start, hay.len()));
    Some(())
}

fn limit_arg(ctx: &Context, args: &[Value], i: usize) -> Res<usize> {
    Ok(match opt_int(ctx, args, i)? {
        Some(n) if n >= 0 => usize::try_from(n).unwrap_or(usize::MAX),
        _ => usize::MAX,
    })
}
/// The most pieces a split makes: argument `i` counts pieces, or splits when argument `by_splits` is truthy.
fn pieces_limit(ctx: &Context, args: &[Value], i: usize, by_splits: usize) -> Res<usize> {
    let limit = limit_arg(ctx, args, i)?;
    Ok(if flag(ctx, args, by_splits)? { limit.saturating_add(1) } else { limit })
}


fn texts(ctx: &Context, t: &Text, spans: &[(usize, usize)]) -> Res<Value> {
    let mut items = Vec::new();
    reserve(ctx, &mut items, spans.len())?;
    for &(a, b) in spans { items.push(make(ctx, &t.bytes()[a..b])?); }
    list(ctx, items)
}

fn split(ctx: &Context, args: &[Value]) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let limit = pieces_limit(ctx, args, 2, 3)?;
    let Some(sep) = opt_text(ctx, args, 1)? else {
        if ctx.rules().has(Rules::SPLIT_WHITESPACE) {
            let by_whitespace = [arg(args, 0), arg(args, 2), arg(args, 3)];
            return split_whitespace(ctx, &by_whitespace);
        }
        return if limit == 0 { list(ctx, Vec::new()) } else { list(ctx, vec![make(ctx, t.bytes())?]) };
    };
    if limit == 0 { return list(ctx, Vec::new()); }
    if sep.bytes().is_empty() {
        let mut items = Vec::new();
        let n = t.units().min(limit);
        reserve(ctx, &mut items, n)?;
        for i in 0..n { items.push(make(ctx, &t.slice(i, i + 1))?); }
        return list(ctx, items);
    }
    let mut spans = Vec::new();
    if ranges(t.bytes(), sep.bytes(), limit, &mut spans).is_none() { return ctx.exhausted(); }
    texts(ctx, &t, &spans)
}

fn is_space_byte(b: u8) -> bool { matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r') }

fn split_whitespace(ctx: &Context, args: &[Value]) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let limit = pieces_limit(ctx, args, 1, 2)?;
    let bytes = t.bytes();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    let step = |i: usize| -> (usize, bool) {
        match t.str() {
            Some(s) => s[i..].chars().next().map_or((1, false), |c| (c.len_utf8(), c.is_whitespace())),
            None => (1, is_space_byte(bytes[i])),
        }
    };
    while i < bytes.len() && spans.len() < limit {
        let (n, space) = step(i);
        if space { i += n; continue; }
        if spans.len() + 1 == limit {
            if spans.try_reserve(1).is_err() { return ctx.exhausted(); }
            spans.push((i, bytes.len()));
            break;
        }
        let start = i;
        while i < bytes.len() && !step(i).1 { i += step(i).0; }
        if spans.try_reserve(1).is_err() { return ctx.exhausted(); }
        spans.push((start, i));
    }
    texts(ctx, &t, &spans)
}

fn split_lines(ctx: &Context, args: &[Value]) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let keep = flag(ctx, args, 1)?;
    let bytes = t.bytes();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let (mut start, mut i) = (0, 0);
    while i < bytes.len() {
        let width = match bytes[i] { b'\n' => 1, b'\r' if bytes.get(i + 1) == Some(&b'\n') => 2, b'\r' => 1, _ => 0 };
        if width == 0 { i += 1; continue; }
        if spans.try_reserve(1).is_err() { return ctx.exhausted(); }
        spans.push((start, if keep { i + width } else { i }));
        i += width;
        start = i;
    }
    if start < bytes.len() {
        if spans.try_reserve(1).is_err() { return ctx.exhausted(); }
        spans.push((start, bytes.len()));
    }
    texts(ctx, &t, &spans)
}

fn join(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (items, sep) = if ctx.text_of(&arg(args, 0)).is_some() && opt(args, 1).is_some_and(|v| !v.is_text()) {
        (arg(args, 1), opt_text(ctx, args, 0)?)
    } else {
        (arg(args, 0), opt_text(ctx, args, 1)?)
    };
    let style = ctx.rules().display();
    let mode = ctx.rules().units();
    let default: &[u8] = if style == DisplayStyle::Join { b"," } else { b"" };
    let sep_bytes = sep.as_ref().map_or(default, |s| s.bytes());
    let strict = super::library::strict_calls(ctx);
    let whole = !strict || (opt(args, 2).is_none() && opt(args, 3).is_none());
    if whole && mode != UTF16 && sep.as_ref().is_none_or(|s| s.mode == mode) {
        let budget = ctx.text_budget();
        match with_sequence(ctx, &items, |all| join_texts(all, sep_bytes, mode, budget))? {
            Some(Some(buffer)) => return alloc_text(ctx, Text { mode, buffer, symbol: false }),
            Some(None) => return ctx.exhausted(),
            None => {}
        }
    }
    let all = snapshot(ctx, &items)?;
    let (from, to) = if strict {
        inclusive(ctx, all.len(), opt_int(ctx, args, 2)?, opt_int(ctx, args, 3)?)
    } else {
        (0, all.len())
    };
    // Texts of the module's spelling and numbers, which show in ASCII, join into a valid text,
    // except that UTF-16 may join the halves of a pair.
    let mut valid = mode != UTF16 && sep.as_ref().is_none_or(|s| s.mode == mode);
    let mut pieces = Vec::new();
    reserve(ctx, &mut pieces, to - from)?;
    let mut total = 0usize;
    for (i, e) in all[from..to].iter().enumerate() {
        let piece = match ctx.text_of(e) {
            Some(t) => { valid &= t.mode == mode; Piece::Text(t) }
            None if is_number(e) => Piece::Shown(ctx.display_bytes(e, false)?),
            None if e.is_empty() && style == DisplayStyle::Join => Piece::Shown(Vec::new()),
            None if style == DisplayStyle::Join => { valid = false; Piece::Shown(ctx.display_bytes(e, false)?) }
            None if strict => {
                return ctx.detail(TYPE, &alloc::format!("invalid value (at index {}) in table for 'concat'", from + i + 1));
            }
            None => {
                let kind = ctx.kind_name(e);
                return ctx.detail(TYPE, &alloc::format!("sequence item {i}: expected str instance, {kind} found"));
            }
        };
        total = total.saturating_add(piece.bytes().len() + if i > 0 { sep_bytes.len() } else { 0 });
        if total > ctx.text_budget() { return ctx.oversized("string length"); }
        pieces.push(piece);
    }
    let mut parts = Vec::new();
    reserve(ctx, &mut parts, pieces.len() * 2)?;
    for (i, piece) in pieces.iter().enumerate() {
        if i > 0 && !sep_bytes.is_empty() { parts.push(sep_bytes); }
        parts.push(piece.bytes());
    }
    if !valid {
        let mut out = Vec::new();
        reserve(ctx, &mut out, total)?;
        for part in &parts { out.extend_from_slice(part); }
        return make(ctx, &out);
    }
    let Some(buffer) = crate::string::StrCore::try_concat_n(&parts) else { return ctx.exhausted() };
    alloc_text(ctx, Text { mode, buffer, symbol: false })
}

/// `all` joined by `sep` when every one is a text of the spelling `mode`, or None. Some(None)
/// when the result would pass `budget` or memory ran out.
fn join_texts(all: &[Value], sep: &[u8], mode: u32, budget: usize) -> Option<Option<crate::string::StrCore>> {
    let mut total = sep.len().saturating_mul(all.len().saturating_sub(1));
    for v in all {
        let word = v.word();
        if let Some(s) = super::Short::of(word) {
            if s.mode() != mode { return None; }
            total = total.saturating_add(s.bytes().len());
            continue;
        }
        if word.tag != abi::TEXT || word.aux & (abi::TEXT_MODE | abi::TEXT_SYMBOL) != mode { return None; }
        // SAFETY: the borrowed sequence owns its texts.
        let text = unsafe { super::text_view(word) };
        if !text.buffer.try_flatten() { return Some(None); }
        total = total.saturating_add(text.buffer.len());
    }
    if total > budget { return Some(None); }
    Some(crate::string::StrCore::try_filled(total, |out| {
        let mut at = 0;
        for (i, v) in all.iter().enumerate() {
            if i > 0 {
                out[at..at + sep.len()].copy_from_slice(sep);
                at += sep.len();
            }
            if let Some(s) = super::Short::of(v.word()) {
                let bytes = s.bytes();
                out[at..at + bytes.len()].copy_from_slice(bytes);
                at += bytes.len();
                continue;
            }
            // SAFETY: as above.
            let text = unsafe { super::text_view(v.word()) };
            let bytes = text.buffer.as_bytes();
            out[at..at + bytes.len()].copy_from_slice(bytes);
            at += bytes.len();
        }
    }))
}

/// One piece of a join: a text, or the bytes a value shows as.
enum Piece {
    Text(Text),
    Shown(Vec<u8>),
}

impl Piece {
    fn bytes(&self) -> &[u8] {
        match self { Self::Text(t) => t.bytes(), Self::Shown(b) => b }
    }
}

fn replace(ctx: &Context, args: &[Value], first_only: bool) -> Res<Value> {
    let (t, from, to) = (text_arg(ctx, args, 0)?, text_arg(ctx, args, 1)?, text_arg(ctx, args, 2)?);
    let mut remaining = if first_only { 1 } else { limit_arg(ctx, args, 3)? };
    let hay = t.bytes();
    let mut out = Vec::new();
    let mut at = 0;
    if from.bytes().is_empty() {
        let units = t.units();
        for i in 0..=units {
            if remaining > 0 { reserve(ctx, &mut out, to.bytes().len())?; out.extend_from_slice(to.bytes()); remaining -= 1; }
            if i < units { let piece = t.slice(i, i + 1); reserve(ctx, &mut out, piece.len())?; out.extend_from_slice(&piece); }
        }
        return make(ctx, &out);
    }
    while remaining > 0 {
        let Some(found) = search::find_from(hay, from.bytes(), at) else { break };
        reserve(ctx, &mut out, found - at + to.bytes().len())?;
        out.extend_from_slice(&hay[at..found]);
        out.extend_from_slice(to.bytes());
        at = found + from.bytes().len();
        remaining -= 1;
        if out.len() > ctx.text_budget() { return ctx.oversized("string length"); }
    }
    reserve(ctx, &mut out, hay.len() - at)?;
    out.extend_from_slice(&hay[at..]);
    make(ctx, &out)
}

fn map_case(ctx: &Context, args: &[Value], upper: bool) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let out = match t.str() {
        Some(s) => (if upper { s.to_uppercase() } else { s.to_lowercase() }).into_bytes(),
        None => if upper { t.bytes().to_ascii_uppercase() } else { t.bytes().to_ascii_lowercase() },
    };
    make(ctx, &out)
}

fn capitalize(ctx: &Context, args: &[Value]) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let out = match t.str() {
        Some(s) => {
            let mut chars = s.chars();
            let mut out = String::with_capacity(s.len());
            if let Some(c) = chars.next() { out.extend(c.to_uppercase()); }
            out.push_str(&chars.as_str().to_lowercase());
            out.into_bytes()
        }
        None => {
            let mut b = t.bytes().to_ascii_lowercase();
            if let Some(f) = b.first_mut() { f.make_ascii_uppercase(); }
            b
        }
    };
    make(ctx, &out)
}

fn trimmed<'a>(t: &'a Text, set: Option<&[u32]>, front: bool, back: bool) -> &'a [u8] {
    match t.str() {
        Some(s) => {
            let pred = |c: char| match set { None => c.is_whitespace(), Some(cs) => cs.contains(&(c as u32)) };
            let s = if front { s.trim_start_matches(pred) } else { s };
            let s = if back { s.trim_end_matches(pred) } else { s };
            s.as_bytes()
        }
        None => {
            let pred = |b: u8| match set { None => is_space_byte(b), Some(cs) => cs.contains(&u32::from(b)) };
            let mut b = t.bytes();
            while front && b.first().is_some_and(|&x| pred(x)) { b = &b[1..]; }
            while back && b.last().is_some_and(|&x| pred(x)) { b = &b[..b.len() - 1]; }
            b
        }
    }
}

fn trim(ctx: &Context, args: &[Value], front: bool, back: bool) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let set = match opt_text(ctx, args, 1)? { Some(c) => Some(cps(ctx, &c)?), None => None };
    make(ctx, trimmed(&t, set.as_deref(), front, back))
}

fn trim_edge(ctx: &Context, args: &[Value], front: bool) -> Res<Value> {
    let (t, affix) = (text_arg(ctx, args, 0)?, text_arg(ctx, args, 1)?);
    let (b, a) = (t.bytes(), affix.bytes());
    let cut = if front { b.starts_with(a).then(|| &b[a.len()..]) } else { b.ends_with(a).then(|| &b[..b.len() - a.len()]) };
    make(ctx, cut.unwrap_or(b))
}

fn repeat(ctx: &Context, args: &[Value]) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let n = ctx.to_int(&arg(args, 1))?;
    let throws = ctx.rules().has(Rules::IMPOSSIBLE_SIZES_THROW);
    if throws && (n < 0 || n == i64::MAX) {
        return ctx.oversized(&alloc::format!("count value: {}", ctx.display_plain(&arg(args, 1), false)?));
    }
    if n < 0 && ctx.rules().has(Rules::MISSING_THROWS) { return ctx.raise(abi::DOMAIN); }
    if t.bytes().is_empty() { return make(ctx, &[]); }
    let n = usize::try_from(n).unwrap_or(0);
    let total = t.bytes().len().checked_mul(n);
    if throws && total.is_none_or(|x| x > ctx.text_budget()) { return ctx.oversized("string length"); }
    if total.is_none_or(|x| x > ctx.text_budget()) { return ctx.detail(abi::OVERFLOW, "resulting string too large"); }
    let mut out = Vec::new();
    reserve(ctx, &mut out, t.bytes().len() * n)?;
    for _ in 0..n { out.extend_from_slice(t.bytes()); }
    make(ctx, &out)
}

fn pad(ctx: &Context, args: &[Value], front: bool, center: bool) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let width = usize::try_from(ctx.to_int(&arg(args, 1))?).unwrap_or(0);
    let fill = opt_text(ctx, args, 2)?;
    let len = t.units();
    let need = width.saturating_sub(len);
    let fill_units = match &fill { Some(f) => units_of(ctx, f)?, None => vec![0x20] };
    if need == 0 || fill_units.is_empty() { return make(ctx, t.bytes()); }
    if need > ctx.text_budget() { return ctx.oversized("string length"); }
    let make_pad = |n: usize| -> Vec<u8> {
        let units: Vec<u32> = fill_units.iter().copied().cycle().take(n).collect();
        encode_units(t.mode, &units)
    };
    let (left, right) = if center {
        let left = need / 2 + (need & width & 1);
        (left, need - left)
    } else if front {
        (need, 0)
    } else {
        (0, need)
    };
    let (l, r) = (make_pad(left), make_pad(right));
    joined(ctx, &[&l[..], t.bytes(), &r[..]])
}

fn reverse(ctx: &Context, args: &[Value]) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let mut units = cps(ctx, &t)?;
    units.reverse();
    let mut out = Vec::new();
    reserve(ctx, &mut out, t.bytes().len())?;
    for u in units { push_cp(t.mode, &mut out, u); }
    make(ctx, &out)
}

fn compare(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (a, b) = (text_arg(ctx, args, 0)?, text_arg(ctx, args, 1)?);
    let order = match (a.str(), b.str()) {
        (Some(x), Some(y)) if a.mode == UTF16 => smuggle::cmp_utf16(x, y),
        (Some(x), Some(y)) => smuggle::cmp_code_points(x, y),
        _ => a.bytes().cmp(b.bytes()),
    };
    Ok(Value::int(order as i64))
}

fn difference(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (a, b) = (text_arg(ctx, args, 0)?, text_arg(ctx, args, 1)?);
    let (x, y) = (units_of(ctx, &a)?, units_of(ctx, &b)?);
    let (m, n) = (x.len(), y.len());
    for (&p, &q) in x.iter().zip(&y) {
        if p != q { return Ok(Value::int(i64::from(p) - i64::from(q))); }
    }
    Ok(Value::int(m as i64 - n as i64))
}

fn count(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (h, n) = (text_arg(ctx, args, 0)?, text_arg(ctx, args, 1)?);
    if n.bytes().is_empty() { return Ok(unit_value(ctx, h.units() + 1)); }
    Ok(unit_value(ctx, search::count(h.bytes(), n.bytes(), usize::MAX)))
}

#[derive(Clone, Copy, PartialEq)]
enum Class { Digit, Alpha, Space, Upper, Lower }

fn classify(ctx: &Context, args: &[Value], class: Class) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let (mut total, mut hits, mut upper, mut lower) = (0usize, 0usize, 0usize, 0usize);
    each_char(&t, |c| {
        total += 1;
        upper += usize::from(c.is_uppercase());
        lower += usize::from(c.is_lowercase());
        hits += usize::from(match class {
            Class::Digit => c.is_ascii_digit() || (!c.is_ascii() && c.is_numeric()),
            Class::Alpha => c.is_alphabetic(),
            Class::Space => c.is_whitespace(),
            Class::Upper | Class::Lower => c.is_uppercase() || c.is_lowercase(),
        });
    });
    let result = match class {
        Class::Upper => upper > 0 && lower == 0,
        Class::Lower => lower > 0 && upper == 0,
        _ => total > 0 && hits == total,
    };
    Ok(Value::bool(result))
}

fn code_point_at(ctx: &Context, args: &[Value]) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let i = opt_int(ctx, args, 1)?.unwrap_or(base(ctx));
    let Some(p) = position(ctx, i, t.units()) else { return Ok(Value::NIL) };
    let unit = t.at(p);
    if t.mode == UTF16 && (0xd800..0xdc00).contains(&unit) && p + 1 < t.units() {
        let low = t.at(p + 1);
        if (0xdc00..0xe000).contains(&low) {
            return Ok(Value::int(i64::from(0x10000 + ((unit - 0xd800) << 10) + (low - 0xdc00))));
        }
    }
    Ok(Value::int(i64::from(unit)))
}

fn insert(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (t, piece) = (text_arg(ctx, args, 0)?, text_arg(ctx, args, 2)?);
    let at = gap(ctx, t.units(), ctx.to_int(&arg(args, 1))?);
    let (head, tail) = (t.slice(0, at), t.slice(at, usize::MAX));
    joined(ctx, &[&head[..], piece.bytes(), &tail[..]])
}

fn remove(ctx: &Context, args: &[Value]) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let at = gap(ctx, t.units(), ctx.to_int(&arg(args, 1))?);
    let count = usize::try_from(opt_int(ctx, args, 2)?.unwrap_or(1)).unwrap_or(0);
    let (head, tail) = (t.slice(0, at), t.slice(at.saturating_add(count), usize::MAX));
    joined(ctx, &[&head[..], &tail[..]])
}

fn partition(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (t, sep) = (text_arg(ctx, args, 0)?, text_arg(ctx, args, 1)?);
    if sep.bytes().is_empty() { return ctx.raise(abi::DOMAIN); }
    let parts = match search::find(t.bytes(), sep.bytes()) {
        Some(at) => [
            make(ctx, &t.bytes()[..at])?, make(ctx, sep.bytes())?, make(ctx, &t.bytes()[at + sep.bytes().len()..])?,
        ],
        None => [make(ctx, t.bytes())?, make(ctx, b"")?, make(ctx, b"")?],
    };
    ctx.new_list(abi::TUPLE, parts.into_iter().collect())
}

/// The arguments of a `{}` template and the position of the next automatic field.
struct Fields<'a> {
    ctx: &'a Context,
    rest: &'a [Value],
    auto: usize,
}

impl Fields<'_> {
    fn base(&mut self, name: &[u8]) -> Res<Value> {
        let ctx = self.ctx;
        let found = if name.is_empty() {
            self.auto += 1;
            self.rest.get(self.auto - 1).cloned()
        } else if name.iter().all(u8::is_ascii_digit) {
            let n = core::str::from_utf8(name).ok().and_then(|s| s.parse::<usize>().ok());
            n.and_then(|n| self.rest.get(n)).cloned()
        } else {
            let key = make(ctx, name)?;
            match self.rest.last() {
                Some(m) if m.table_kind() == Some(abi::MAP) => ctx.raw_get(m, &key)?,
                _ => None,
            }
        };
        match found {
            Some(v) => Ok(v),
            None => ctx.raise(BOUNDS),
        }
    }

    /// A field name with its `.attribute` and `[index]` accessors.
    fn path(&mut self, field: &[u8]) -> Res<Value> {
        let ctx = self.ctx;
        let stop = |s: &[u8]| s.iter().position(|&c| c == b'.' || c == b'[');
        let (name, mut path) = field.split_at(stop(field).unwrap_or(field.len()));
        let mut v = self.base(name)?;
        while let Some(&first) = path.first() {
            if first == b'.' {
                let end = stop(&path[1..]).map_or(path.len(), |p| p + 1);
                v = ctx.field(&v, &make(ctx, &path[1..end])?)?;
                path = &path[end..];
            } else if first == b'[' {
                let Some(close) = path.iter().position(|&c| c == b']') else { return ctx.raise(abi::MALFORMED) };
                let key = &path[1..close];
                let index = if !key.is_empty() && key.iter().all(u8::is_ascii_digit) {
                    core::str::from_utf8(key).ok().and_then(|s| s.parse::<i64>().ok()).map(Value::int)
                } else {
                    None
                };
                let key = match index { Some(k) => k, None => make(ctx, key)? };
                v = ctx.get(&v, &key)?;
                path = &path[close + 1..];
            } else {
                return ctx.raise(abi::MALFORMED);
            }
        }
        Ok(v)
    }

    /// A specification with its nested `{}` fields replaced by their text.
    fn expand(&mut self, spec: &[u8]) -> Res<Vec<u8>> {
        let ctx = self.ctx;
        let mut out = Vec::new();
        let mut i = 0;
        while i < spec.len() {
            if spec[i] != b'{' {
                ctx.push(&mut out, spec[i])?;
                i += 1;
                continue;
            }
            let Some(close) = spec[i..].iter().position(|&c| c == b'}') else { return ctx.raise(abi::MALFORMED) };
            let v = self.path(&spec[i + 1..i + close])?;
            let piece = ctx.display_bytes(&v, false)?;
            reserve(ctx, &mut out, piece.len())?;
            out.extend_from_slice(&piece);
            i += close + 1;
        }
        Ok(out)
    }
}

/// The index of the `}` closing the field that opens before `t[from]`.
fn field_end(t: &[u8], from: usize) -> Option<usize> {
    let mut depth = 1usize;
    for (i, &c) in t.iter().enumerate().skip(from) {
        match c {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 { return Some(i); }
            }
            _ => {}
        }
    }
    None
}

fn format_braces(ctx: &Context, args: &[Value]) -> Res<Value> {
    let template = text_arg(ctx, args, 0)?;
    let t = template.bytes();
    let mut fields = Fields { ctx, rest: args.get(1..).unwrap_or(&[]), auto: 0 };
    let malformed = || ctx.raise::<Value>(abi::MALFORMED);
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < t.len() {
        match t[i] {
            b'{' if t.get(i + 1) == Some(&b'{') => { out.push(b'{'); i += 2; }
            b'}' if t.get(i + 1) == Some(&b'}') => { out.push(b'}'); i += 2; }
            b'}' => return malformed(),
            b'{' => {
                let Some(end) = field_end(t, i + 1) else { return malformed() };
                let field = &t[i + 1..end];
                i = end + 1;
                let (head, spec) = match field.iter().position(|&c| c == b':') {
                    Some(p) => (&field[..p], &field[p + 1..]),
                    None => (field, &[][..]),
                };
                let (name, conversion) = match head.iter().position(|&c| c == b'!') {
                    Some(p) => (&head[..p], head.get(p + 1).copied()),
                    None => (head, None),
                };
                let mut v = fields.path(name)?;
                match conversion {
                    None | Some(b's') => {}
                    Some(b'r') => v = make(ctx, &ctx.display_bytes(&v, true)?)?,
                    _ => return malformed(),
                }
                let spec = fields.expand(spec)?;
                let Ok(spec) = core::str::from_utf8(&spec) else { return malformed() };
                let piece = format_one(ctx, &v, false, spec)?;
                reserve(ctx, &mut out, piece.len())?;
                out.extend_from_slice(&piece);
                if out.len() > ctx.text_budget() { return ctx.oversized("string length"); }
            }
            c => { out.push(c); i += 1; }
        }
    }
    make(ctx, &out)
}

fn format_percent(ctx: &Context, args: &[Value]) -> Res<Value> {
    let template = text_arg(ctx, args, 0)?;
    let t = template.bytes();
    let mut values: Vec<Value> = args.get(1..).unwrap_or(&[]).to_vec();
    let mapping = match values.as_slice() {
        [only] if only.table_kind() == Some(abi::MAP) => Some(only.clone()),
        _ => None,
    };
    if let [only] = values.as_slice() {
        if only.table_kind() == Some(abi::TUPLE) || (only.table_kind() == Some(abi::LIST) && ctx.rules().has(abi::Rules::PERCENT_FORMATS)) {
            let items = snapshot(ctx, only)?;
            values = items;
        }
    }
    let malformed = || ctx.raise::<Value>(abi::MALFORMED);
    let mode = ctx.rules().units();
    let mut out = Vec::new();
    let (mut next, mut i) = (0usize, 0usize);
    let take = |next: &mut usize| -> Res<Value> {
        *next += 1;
        match values.get(*next - 1) {
            Some(v) => Ok(v.clone()),
            None => ctx.raise(BOUNDS),
        }
    };
    while i < t.len() {
        if t[i] != b'%' {
            out.push(t[i]);
            i += 1;
            continue;
        }
        if t.get(i + 1) == Some(&b'%') { out.push(b'%'); i += 2; continue; }
        let mut j = i + 1;
        let mut named = None;
        if t.get(j) == Some(&b'(') {
            let Some(close) = t[j..].iter().position(|&c| c == b')') else { return malformed() };
            named = Some(&t[j + 1..j + close]);
            j += close + 1;
        }
        let mut flags: Vec<u8> = Vec::new();
        let mut after_dot = false;
        while let Some(&c) = t.get(j) {
            match c {
                b'-' | b'+' | b' ' | b'#' | b'0'..=b'9' => flags.push(c),
                b'.' => { after_dot = true; flags.push(c); }
                b'*' => {
                    let n = ctx.to_int(&take(&mut next)?)?;
                    if after_dot {
                        if n < 0 { flags.pop(); } else { flags.extend_from_slice(n.to_string().as_bytes()); }
                    } else {
                        if n < 0 { flags.insert(0, b'-'); }
                        flags.extend_from_slice(n.unsigned_abs().to_string().as_bytes());
                    }
                }
                _ => break,
            }
            j += 1;
        }
        let Ok((spec, used)) = printf::Spec::parse(&flags, 9) else { return malformed() };
        let Some(&conv) = t.get(j) else { return malformed() };
        if used != flags.len() { return malformed(); }
        i = j + 1;
        let v = match (named, &mapping) {
            (Some(name), Some(map)) => match ctx.raw_get(map, &make(ctx, name)?)? {
                Some(v) => v,
                None => return ctx.raise(MISSING),
            },
            (Some(_), None) => return ctx.detail(TYPE, "format requires a mapping"),
            (None, _) => take(&mut next)?,
        };
        let piece: Vec<u8> = match conv {
            b'd' | b'i' => printf::format_signed(&spec, percent_int(ctx, &v)?),
            b'u' | b'o' | b'x' | b'X' => printf::format_unsigned(&spec, percent_int(ctx, &v)? as u64, conv),
            b'e' | b'E' | b'f' | b'F' | b'g' | b'G' => printf::format_float(&spec, ctx.to_num(&v)?, conv),
            b'c' => {
                let mut one = Vec::new();
                push_cp(mode, &mut one, u32::try_from(ctx.to_int(&v)?).map_err(|_| ctx.fail(EXCEPTION, BOUNDS))?);
                pad_units(&spec, mode, one)
            }
            b'q' => {
                let raw = ctx.display_bytes(&v, false)?;
                let mut quoted = Vec::with_capacity(raw.len() + 2);
                quoted.push(b'"');
                for &c in &raw {
                    match c {
                        b'"' | b'\\' | b'\n' => { quoted.push(b'\\'); quoted.push(c); }
                        b'\r' => quoted.extend_from_slice(b"\\r"),
                        0 => quoted.extend_from_slice(b"\\000"),
                        _ => quoted.push(c),
                    }
                }
                quoted.push(b'"');
                quoted
            }
            b'a' => pad_units(&spec, mode, shorten(ctx, &ascii_escape(&ctx.display_bytes(&v, true)?), spec.precision)?),
            b's' | b'r' => pad_units(&spec, mode, shorten(ctx, &ctx.display_bytes(&v, conv == b'r')?, spec.precision)?),
            _ => return malformed(),
        };
        reserve(ctx, &mut out, piece.len())?;
        out.extend_from_slice(&piece);
        if out.len() > ctx.text_budget() { return ctx.oversized("string length"); }
    }
    make(ctx, &out)
}

/// The integer of a `%d`-style conversion: a float is truncated.
fn percent_int(ctx: &Context, v: &Value) -> Res<i64> {
    if v.tag() == abi::NUM || v.tag() == abi::FLOAT32 {
        let x = v.as_num().unwrap_or(f64::NAN);
        let t = libm::trunc(x);
        if !t.is_finite() { return ctx.raise(abi::OVERFLOW); }
        return Ok(t as i64);
    }
    ctx.to_int(v)
}

fn ascii_escape(bytes: &[u8]) -> Vec<u8> {
    let Ok(s) = core::str::from_utf8(bytes) else { return bytes.to_vec() };
    let mut out = Vec::with_capacity(bytes.len());
    for c in s.chars() {
        match c as u32 {
            0..=127 => out.push(c as u8),
            n @ 128..=255 => out.extend_from_slice(alloc::format!("\\x{n:02x}").as_bytes()),
            n @ 256..=0xffff => out.extend_from_slice(alloc::format!("\\u{n:04x}").as_bytes()),
            n => out.extend_from_slice(alloc::format!("\\U{n:08x}").as_bytes()),
        }
    }
    out
}

fn shorten(ctx: &Context, bytes: &[u8], precision: Option<usize>) -> Res<Vec<u8>> {
    let Some(p) = precision else { return Ok(bytes.to_vec()) };
    match Text::new(ctx.rules().units(), bytes) {
        Some(t) => Ok(t.slice(0, p).into_owned()),
        None => ctx.exhausted(),
    }
}

fn pad_units(spec: &printf::Spec, mode: u32, body: Vec<u8>) -> Vec<u8> {
    let units = Text::new(mode, &body).map_or(body.len(), |t| t.units());
    let fill = spec.width.unwrap_or(0).saturating_sub(units);
    let mut out = Vec::with_capacity(body.len() + fill);
    if spec.minus {
        out.extend_from_slice(&body);
        out.resize(out.len() + fill, b' ');
    } else {
        out.resize(fill, b' ');
        out.extend_from_slice(&body);
    }
    out
}

fn pattern_error(ctx: &Context, e: luapat::PatError) -> Res<Value> {
    let message = ctx.new_text(&e.0)?;
    ctx.raise_value(message)
}

fn capture_value(ctx: &Context, t: &Text, c: Capture) -> Res<Value> {
    match c {
        Capture::Str(a, b) => make(ctx, &t.bytes()[a..b]),
        Capture::Position(p) => Ok(Value::int(t.unit_of_byte(p) as i64 + base(ctx))),
    }
}

fn pattern_find(ctx: &Context, args: &[Value], find: bool) -> Res<Value> {
    let (t, pattern) = (text_arg(ctx, args, 0)?, text_arg(ctx, args, 1)?);
    let init = match opt_int(ctx, args, 2)? {
        Some(i) => t.locate(gap(ctx, t.units(), i)).0,
        None => 0,
    };
    let plain = find && flag(ctx, args, 3)?;
    let found = match luapat::find(t.bytes(), pattern.bytes(), init, plain, find) {
        Ok(Some(f)) => f,
        Ok(None) => return Ok(Value::NIL),
        Err(e) => return pattern_error(ctx, e),
    };
    let mut values = Vec::new();
    reserve(ctx, &mut values, found.captures.len() + 2)?;
    if find {
        values.push(index_out(ctx, t.unit_of_byte(found.start)));
        values.push(Value::int((t.unit_of_byte(found.end) as i64) - 1 + base(ctx)));
    }
    for c in found.captures { values.push(capture_value(ctx, &t, c)?); }
    give(ctx, values)
}

fn pattern_iterate(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (t, pattern) = (text_arg(ctx, args, 0)?, text_arg(ctx, args, 1)?);
    let src = t.bytes();
    let mut matcher = Matcher::new(src, pattern.bytes());
    let mut items = Vec::new();
    let (mut s, mut last) = (0usize, usize::MAX);
    let restarts = super::library::strict_calls(ctx);
    while s <= src.len() {
        matcher.reset();
        let end = match matcher.match_at(s) { Ok(e) => e, Err(e) => return pattern_error(ctx, e) };
        match end {
            Some(e) if restarts || e != last => {
                let captures = match matcher.captures(s, e, true) { Ok(c) => c, Err(e) => return pattern_error(ctx, e) };
                let mut values = Vec::new();
                reserve(ctx, &mut values, captures.len())?;
                for c in captures { values.push(capture_value(ctx, &t, c)?); }
                let item = if values.len() == 1 { values.remove(0) } else { ctx.new_list(abi::TUPLE, values)? };
                ctx.push(&mut items, item)?;
                s = if restarts && e == s { e + 1 } else { e };
                last = e;
            }
            _ => s += 1,
        }
    }
    let all = list(ctx, items)?;
    ctx.iterate(&all, 0)
}

fn pattern_replace(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (t, pattern) = (text_arg(ctx, args, 0)?, text_arg(ctx, args, 1)?);
    let replacement = arg(args, 2);
    let src = t.bytes();
    let limit = match opt_int(ctx, args, 3)? { Some(n) => usize::try_from(n).unwrap_or(0), None => src.len() + 1 };
    let (anchored, pat) = match pattern.bytes().split_first() {
        Some((b'^', rest)) => (true, rest),
        _ => (false, pattern.bytes()),
    };
    let literal = ctx.text_of(&replacement);
    if literal.is_none() && !is_number(&replacement) && !ctx.is_callable(&replacement) && replacement.table_kind().is_none() {
        return ctx.bad_argument(3, "string/function/table", Some(&replacement));
    }
    let literal = match literal {
        Some(l) => Some(l),
        None if is_number(&replacement) => Some(text_arg(ctx, args, 2)?),
        None => None,
    };
    let mut matcher = Matcher::new(src, pat);
    let mut out = Vec::new();
    let (mut s, mut last, mut n) = (0usize, usize::MAX, 0usize);
    while n < limit {
        matcher.reset();
        let end = match matcher.match_at(s) { Ok(e) => e, Err(e) => return pattern_error(ctx, e) };
        match end {
            Some(e) if e != last => {
                n += 1;
                let replaced = match &literal {
                    Some(l) => {
                        let pieces = match luapat::expand_repl(&matcher, l.bytes(), s, e) { Ok(p) => p, Err(e) => return pattern_error(ctx, e) };
                        let mut bytes = Vec::new();
                        for p in pieces {
                            match p {
                                ReplPiece::Lit(b) => bytes.extend_from_slice(b),
                                ReplPiece::Capture(Capture::Str(a, b)) => bytes.extend_from_slice(&src[a..b]),
                                ReplPiece::Capture(Capture::Position(p)) => {
                                    bytes.extend_from_slice((t.unit_of_byte(p) as i64 + base(ctx)).to_string().as_bytes());
                                }
                            }
                        }
                        Some(bytes)
                    }
                    None => {
                        let captures = match matcher.captures(s, e, true) { Ok(c) => c, Err(e) => return pattern_error(ctx, e) };
                        let mut values = Vec::new();
                        for c in captures { ctx.push(&mut values, capture_value(ctx, &t, c)?)?; }
                        let result = if ctx.is_callable(&replacement) {
                            ctx.call_free(&replacement, values)?
                        } else {
                            ctx.get(&replacement, &values[0])?
                        };
                        match result.tag() {
                            abi::NIL | abi::NULL | abi::HOLE => None,
                            abi::BOOL if result.as_bool() == Some(false) => None,
                            _ if ctx.text_of(&result).is_some() || is_number(&result) => Some(ctx.display_bytes(&result, false)?),
                            _ => {
                                let message = ctx.new_text("invalid replacement value")?;
                                return ctx.raise_value(message);
                            }
                        }
                    }
                };
                let piece = replaced.as_deref().unwrap_or(&src[s..e]);
                reserve(ctx, &mut out, piece.len())?;
                out.extend_from_slice(piece);
                s = e;
                last = e;
            }
            _ if s < src.len() => {
                reserve(ctx, &mut out, 1)?;
                out.push(src[s]);
                s += 1;
            }
            _ => break,
        }
        if out.len() > ctx.text_budget() { return ctx.oversized("string length"); }
        if anchored { break; }
    }
    if s < src.len() {
        reserve(ctx, &mut out, src.len() - s)?;
        out.extend_from_slice(&src[s..]);
    }
    let text = make(ctx, &out)?;
    give(ctx, vec![text, unit_value(ctx, n)])
}

fn digits_arg(ctx: &Context, args: &[Value], i: usize) -> Res<Option<usize>> {
    match opt_int(ctx, args, i)? {
        None => Ok(None),
        Some(d) if (0..=number::MAX_DIGITS as i64).contains(&d) => Ok(Some(d as usize)),
        Some(_) => ctx.raise(abi::DOMAIN),
    }
}

fn number_text(ctx: &Context, s: String) -> Res<Value> {
    make(ctx, s.as_bytes())
}

fn to_fixed(ctx: &Context, args: &[Value]) -> Res<Value> {
    let n = ctx.to_num(&arg(args, 0))?;
    let digits = digits_arg(ctx, args, 1)?.unwrap_or(0);
    number_text(ctx, number::to_fixed(n, digits, ctx.rules().format()))
}

fn to_exponential(ctx: &Context, args: &[Value]) -> Res<Value> {
    let n = ctx.to_num(&arg(args, 0))?;
    let digits = digits_arg(ctx, args, 1)?;
    number_text(ctx, number::to_exponential(n, digits, ctx.rules().format()))
}

fn to_precision(ctx: &Context, args: &[Value]) -> Res<Value> {
    let n = ctx.to_num(&arg(args, 0))?;
    let format = ctx.rules().format();
    match digits_arg(ctx, args, 1)? {
        Some(p) if p >= 1 => number_text(ctx, number::to_precision(n, p, format)),
        Some(_) => ctx.raise(abi::DOMAIN),
        None => number_text(ctx, number::format_number(n, format)),
    }
}

fn to_radix(ctx: &Context, args: &[Value]) -> Res<Value> {
    let v = arg(args, 0);
    let radix = opt_int(ctx, args, 1)?.unwrap_or(10);
    if !(2..=36).contains(&radix) { return ctx.raise(abi::DOMAIN); }
    let format = ctx.rules().format();
    #[cfg(feature = "aot-bigint")]
    if let Some(big) = ctx.big_value(&v) {
        let Some(digits) = big.to_string_radix_checked(radix as u32, ctx.text_budget()) else { return ctx.exhausted() };
        return ctx.new_text(&digits);
    }
    let s = match v.tag() {
        abi::INT | abi::INT32 => number::radix_integer(v.word().bits as i64, radix as u32),
        _ if radix == 10 => number::format_number(ctx.to_num(&v)?, format),
        _ => number::to_radix(ctx.to_num(&v)?, radix as u32, format),
    };
    number_text(ctx, s)
}

fn no_number(ctx: &Context) -> Res<Value> {
    let rules = ctx.rules();
    if rules.has(Rules::COERCES_TO_NUMBER) { Ok(Value::num(f64::NAN)) }
    else if rules.has(Rules::MISSING_THROWS) { ctx.raise(abi::DOMAIN) }
    else { Ok(Value::NIL) }
}

fn parse_integer(ctx: &Context, args: &[Value]) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let radix = opt_int(ctx, args, 1)?.unwrap_or(0);
    let prefixes = ctx.rules().has(Rules::PARSES_PREFIXES);
    let prefix = flag(ctx, args, 2)? || prefixes;
    let parsed = as_str(&t).zip(u32::try_from(radix).ok()).and_then(|(s, r)| number::parse_integer(s, r, prefix));
    match parsed {
        Some(n) if n == libm::trunc(n) && n.abs() < 9.2e18 && !prefixes => Ok(Value::int(n as i64)),
        Some(n) => Ok(Value::num(n)),
        None => parse_failed(ctx, args, 3),
    }
}

fn parse_number(ctx: &Context, args: &[Value]) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let prefix = ctx.rules().has(Rules::PARSES_PREFIXES);
    let parse = |s| if prefix { number::parse_number_prefix(s) } else { number::parse_number_with(s, ctx.rules().format()) };
    match as_str(&t).and_then(parse) {
        Some(n) => Ok(Value::num(n)),
        None => parse_failed(ctx, args, 1),
    }
}

/// The fallback argument at `at` when given, else the module's missing-number outcome.
fn parse_failed(ctx: &Context, args: &[Value], at: usize) -> Res<Value> {
    match args.get(at) {
        Some(fallback) => Ok(fallback.clone()),
        None if ctx.rules().has(Rules::UNPARSABLE_IS_ZERO) => Ok(if at == 3 { Value::int(0) } else { Value::num(0.0) }),
        None => no_number(ctx),
    }
}


fn directive_arg(ctx: &Context, v: &Value) -> Res<Arg> {
    if let Some(t) = ctx.text_of(v) {
        let Some(text) = as_str(&t).map(String::from) else { return ctx.raise(TYPE) };
        let units = smuggle::utf16_units(&text);
        return Ok(match units.as_slice() {
            [one] => Arg::Char(*one, text),
            _ => Arg::Text(text),
        });
    }
    Ok(match v.tag() {
        abi::INT | abi::INT32 => Arg::Int(ctx.to_int(v)?),
        abi::NUM | abi::FLOAT32 => Arg::Float(ctx.to_num(v)?),
        abi::BOOL => Arg::Bool(v.as_bool() == Some(true)),
        abi::NIL => Arg::Empty,
        _ => Arg::Other,
    })
}

/// `TextFormatDirectives(template, values[, mode])`: the formatted text. With mode 1 the
/// message of the error a malformed template or argument gives. NIL when there is none
/// (mode 1) or when the formatting failed (mode 0).
pub(super) fn format_directives(ctx: &Context, args: &[Value]) -> Res<Value> {
    let template = text_arg(ctx, args, 0)?;
    let Some(fmt) = as_str(&template) else { return ctx.raise(TYPE) };
    let values = match opt(args, 1) {
        Some(v) => snapshot(ctx, v)?,
        None => Vec::new(),
    };
    let mut list = Vec::new();
    reserve(ctx, &mut list, values.len())?;
    for v in &values { list.push(directive_arg(ctx, v)?); }
    let result = delphi_format::format_text(fmt, &list, &Locale::default());
    let errors = opt_int(ctx, args, 2)?.unwrap_or(0) == 1;
    match (result, errors) {
        (Ok(s), false) | (Err(s), true) => make(ctx, s.as_bytes()),
        _ => Ok(Value::NIL),
    }
}

fn char_arg(ctx: &Context, args: &[Value], i: usize) -> Res<char> {
    let t = text_arg(ctx, args, i)?;
    match as_str(&t).and_then(|s| s.chars().next()) {
        Some(c) => Ok(c),
        None => ctx.raise(BOUNDS),
    }
}

/// `TextParseDelimited(text, delimiter, quote, strict)`: the items of delimited text as a
/// list: items are split at `delimiter` and may be wrapped in `quote` (doubled inside); unless
/// `strict`, blanks also separate items.
pub(super) fn parse_delimited_items(ctx: &Context, args: &[Value]) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let Some(source) = as_str(&t) else { return ctx.raise(TYPE) };
    let (delimiter, quote) = (char_arg(ctx, args, 1)?, char_arg(ctx, args, 2)?);
    let strict = ctx.truthy(&arg(args, 3))?;
    let items = lumen_common::delimited_text::parse_delimited(source, delimiter, quote, strict);
    let mut out = Vec::new();
    reserve(ctx, &mut out, items.len())?;
    for item in &items { out.push(make(ctx, item.as_bytes())?); }
    list(ctx, out)
}

/// `TextJoinDelimited(items, delimiter, quote, strict)`: the items as delimited text; an item
/// that is empty or holds the delimiter, the quote or (unless `strict`) a blank is quoted.
pub(super) fn join_delimited_items(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (delimiter, quote) = (char_arg(ctx, args, 1)?, char_arg(ctx, args, 2)?);
    let strict = ctx.truthy(&arg(args, 3))?;
    let mut items = Vec::new();
    for e in snapshot(ctx, &arg(args, 0))? {
        let Some(t) = ctx.text_of(&e) else { return ctx.raise(TYPE) };
        let Some(s) = as_str(&t) else { return ctx.raise(TYPE) };
        reserve(ctx, &mut items, 1)?;
        items.push(String::from(s));
    }
    make(ctx, lumen_common::delimited_text::delimited(&items, delimiter, quote, strict).as_bytes())
}
