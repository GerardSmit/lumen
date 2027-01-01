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
#[cfg(feature = "aot-lib-display")]
use super::library::drain;
use super::library::{arg, gap, give, index_out, opt, opt_int, position, reserve, snapshot, span, with_sequence};
use super::number::{self, Num};
use super::*;
use crate::managed::text::{edges, opens_low, seam, units_in};
use crate::string::{StrCore, CONS_MIN};
use alloc::{format, string::{String, ToString}, vec, vec::Vec};
use core::cmp::Ordering;
use crate::aot_abi::dynamic::DisplayStyle;
use lumen_common::arithmetic::trunc_i32_wrapping;
#[cfg(feature = "aot-normalize")]
use lumen_common::collate;
use lumen_common::scan::space_or_mark;
use lumen_common::delphi_format::{self, Arg, Locale};
use lumen_common::fmtspec;
use lumen_common::integer::IntegerBuffer;
use lumen_common::luapat::{self, Capture, Matcher, ReplPiece};
use lumen_common::printf;
use lumen_common::search;
use lumen_common::short_bytes::Room;
use lumen_common::smuggle::{self, Spelling};

#[cfg(feature = "aot-lib-display")]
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
pub(super) fn make(ctx: &Context, bytes: &[u8]) -> Res<Value> {
    let mode = ctx.rules().units();
    if bytes.len() > ctx.text_budget() { return ctx.oversized("string length"); }
    if mode != BYTES && lumen_common::utf::from_utf8(bytes).is_err() { return ctx.raise(ENCODING); }
    if let Some(v) = Value::short(mode, bytes) { return Ok(v); }
    alloc_text(ctx, ctx.try_storage(|| Text::new(mode, bytes))?)
}

/// A text of `bytes`, which are valid in the spelling `mode`: a part of a text cut between characters,
/// or texts joined where no surrogate pair meets.
pub(super) fn cut(ctx: &Context, mode: u32, bytes: &[u8]) -> Res<Value> {
    if let Some(v) = Value::short(mode, bytes) { return Ok(v); }
    let buffer = ctx.try_storage(|| StrCore::try_from_bytes(bytes))?;
    alloc_text(ctx, Text { mode, buffer, symbol: false })
}

/// The text `v` in a buffer of its own. None without the memory for it.
pub(super) fn apart(ctx: &Context, v: &Value) -> Option<Value> {
    let text = ctx.text_of(v)?;
    let buffer = StrCore::try_from_bytes(text.bytes())?;
    alloc_text(ctx, Text { mode: text.mode, buffer, symbol: false }).ok()
}

/// A borrowed range on character boundaries. Keep only the offset and
/// length for large pieces whose owner is small enough to retain.
pub(super) fn piece(ctx: &Context, t: &Text, bytes: &[u8]) -> Res<Value> {
    if bytes.len() < crate::string::VIEW_MIN { return cut(ctx, t.mode, bytes); }
    let buffer = ctx.try_storage(|| t.buffer.try_piece(bytes))?;
    alloc_text(ctx, Text { mode: t.mode, buffer, symbol: false })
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
    /// Only the original function has source. A bound wrapper must not
    /// acquire the text of its target.
    fn source_range(&self, v: &Value) -> Option<(Text, core::ops::Range<usize>)> {
        let sources = &self.state().module.sources;
        if sources.is_empty() { return None; }
        let index = v.with_function(|f| f.target.is_nil().then_some(f.index))??;
        let &[constant, start, end] = sources.get(index as usize)?;
        if constant == abi::NONE { return None; }
        let text = self.text_of(self.constant(constant))?;
        Some((text, start as usize..end as usize))
    }

    pub(super) fn function_source(&self, v: &Value) -> Res<Value> {
        let Some((text, range)) = self.source_range(v) else { return Ok(Value::NIL) };
        make(self, &text.bytes()[range])
    }

    /// The text of a value, a cheap clone of its buffer, flattened so its bytes can be read.
    /// Exhausted memory while flattening is recorded and reads as no text.
    pub(super) fn text_of(&self, v: &Value) -> Option<Text> {
        let t = self.text_raw(v)?;
        self.try_storage(|| t.buffer.try_flatten().then_some(())).ok()?;
        Some(t)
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
            BYTES => {
                if s.len() > self.text_budget() { return self.oversized("string length"); }
                cut(self, BYTES, s.as_bytes())
            }
            mode => {
                let spelling = if mode == UTF16 { Spelling::Utf16 } else { Spelling::CodePoints };
                let spelled = self.try_storage(|| spelling.try_text(s, self.text_budget()))?;
                // try_text already checked the budget and escaped reserved
                // scalars. A Rust str cannot contain unpaired surrogates.
                cut(self, mode, spelled.as_bytes())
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
        // A concatenation of ASCII texts tells its length without being joined.
        let known = v.with_text(|t| (t.mode == BYTES || t.buffer.ascii_hint() || !t.buffer.is_cons()).then(|| t.units()));
        known.flatten().unwrap_or_else(|| self.text_of(v).map_or(0, |t| t.units()))
    }

    /// The units `from..to` as text, clamped. A cut through a surrogate pair keeps the half.
    pub(super) fn text_slice(&self, v: &Value, from: usize, to: usize) -> Res<Value> {
        let Some(t) = self.text_of(v) else { return self.bad_argument(1, "string", Some(v)) };
        if from == 0 && to >= t.units() { return Ok(v.clone()); }
        match t.slice(from, to) {
            alloc::borrow::Cow::Borrowed(bytes) if t.mode == self.rules().units() && bytes.len() <= self.text_budget() => {
                piece(self, &t, bytes)
            }
            other => make(self, &other),
        }
    }

    pub(super) fn text_at(&self, v: &Value, unit: usize) -> Res<Value> {
        let mode = self.rules().units();
        if let Some(done) = with_unit_bytes(v, mode, |bytes| {
            if unit >= bytes.len() { return self.raise(BOUNDS); }
            if bytes.len() == 1 { return Ok(v.clone()); }
            cut(self, mode, &bytes[unit..unit + 1])
        }) { return done; }
        if unit >= self.text_units(v) { return self.raise(BOUNDS); }
        self.text_slice(v, unit, unit + 1)
    }

    /// Value iterators can walk ordinary text by byte offset. The spelling is
    /// fixed for the image, and a lazy concatenation already knows its byte length.
    fn walk_bytes(&self, v: &Value) -> Option<usize> {
        let mode = self.rules().units();
        if let Some(s) = Short::of(v.word()) { return (s.mode() == mode).then(|| s.bytes().len()); }
        v.with_text(|t| (t.mode == mode && !t.symbol).then(|| t.buffer.len())).flatten()
    }

    pub(super) fn text_walk_end(&self, v: &Value) -> usize {
        self.walk_bytes(v).unwrap_or_else(|| self.text_units(v))
    }

    /// Where the bytes of a text of the unit mode of the module are, as long as `v` or another owner holds it, and how
    /// many. A text in its word has no address. None for a symbol and other spellings.
    pub(super) fn text_bytes(&self, v: &Value) -> Option<(usize, usize)> {
        let short = super::Short::of(v.word()).is_some();
        with_plain_bytes(v, self.rules().units(), |bytes| (if short { 0 } else { bytes.as_ptr() as usize }, bytes.len()))
    }

    /// [`Context::text_walk_next`] where the text lies whole and the value fits in a word. Neither runs code of the
    /// program nor makes an object.
    #[inline]
    pub(super) fn text_walk_quick(&self, v: &Value, at: usize) -> Option<(Value, usize)> {
        let mode = self.rules().units();
        with_plain_bytes(v, mode, |bytes| {
            let (end, pair) = walk_end(mode, bytes, at);
            if pair { None } else { Some((Value::short(mode, &bytes[at..end])?, end)) }
        })?
    }

    /// The first `most` characters of a text of the unit mode of the module, all in their words. None for anything else,
    /// and when two smuggled halves make one of them.
    pub(super) fn text_characters(&self, v: &Value, most: usize) -> Res<Option<Vec<Value>>> {
        let mode = self.rules().units();
        let copy = |bytes: &[u8]| {
            let mut out = Vec::new();
            if mode == BYTES || bytes.is_ascii() {
                let bytes = &bytes[..bytes.len().min(most)];
                out.try_reserve_exact(bytes.len()).ok()?;
                out.extend(bytes.iter().filter_map(|b| Value::short(mode, core::slice::from_ref(b))));
                return Some(Some(out));
            }
            let first = |b: &&u8| !matches!(**b, 0x80..0xc0);
            out.try_reserve_exact(bytes.iter().filter(first).count().min(most)).ok()?;
            let mut at = 0;
            while at < bytes.len() && out.len() < most {
                let (end, pair) = walk_end(mode, bytes, at);
                let Some(character) = Value::short(mode, &bytes[at..end]).filter(|_| !pair) else { return Some(None) };
                out.push(character);
                at = end;
            }
            Some(Some(out))
        };
        self.try_storage(|| with_plain_bytes(v, mode, copy).unwrap_or(Some(None)))
    }

    /// One value and the position after it, without counting or locating units
    /// from the start on each step. Only the position survives across calls.
    pub(super) fn text_walk_next(&self, v: &Value, at: usize, total: usize) -> Res<(Value, usize)> {
        use crate::string::index::{Units, Utf16};
        let mode = self.rules().units();
        let next = |bytes: &[u8]| -> Res<(Value, usize)> {
            let (mut end, pair) = walk_end(mode, bytes, at);
            if pair { end += Utf16::width(bytes, end).0; }
            let item = if at == 0 && end == total { v.clone() }
                else if pair { make(self, &bytes[at..end])? }
                else { cut(self, mode, &bytes[at..end])? };
            Ok((item, end))
        };
        if let Some(done) = with_plain_bytes(v, mode, next) { return done; }
        // A matching spelling can only miss here if flattening failed before
        // calling next. Retry the flatten without replaying a completed step.
        if self.walk_bytes(v).is_some() { return self.retry_storage(|| with_plain_bytes(v, mode, next))?; }
        // Symbols, handles and other spellings keep their original unit offsets.
        if mode == UTF16 && at + 1 < total {
            if let Some(t) = self.text_of(v) {
                if (0xD800..0xDC00).contains(&t.at(at)) && (0xDC00..0xE000).contains(&t.at(at + 1)) {
                    return Ok((self.text_slice(v, at, at + 2)?, at + 2));
                }
            }
        }
        Ok((self.text_at(v, at)?, at + 1))
    }

    fn no_symbols(&self, parts: &[Value]) -> Res<()> {
        if parts.iter().any(is_symbol) { self.refuse_symbol("string") } else { Ok(()) }
    }

    /// A symbol stands where `needed` is, a "number" or a "string".
    pub(super) fn refuse_symbol(&self, needed: &str) -> Res<()> {
        if !self.rules().has(Rules::SYMBOLS_DO_NOT_CONVERT) { return Ok(()); }
        self.raise_with(abi::TYPE, abi::MSG_SYMBOL_OPERAND, vec![needed.into()])
    }

    /// The operands formatted and joined once. Under STRICT_CONCAT only text and numbers join
    /// directly and anything else goes through the Concat hook, from the right.
    pub(super) fn concat(&self, parts: &[Value]) -> Res<Value> {
        self.no_symbols(parts)?;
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
        if let Some(joined) = self.concat_words(parts.len(), |i| parts[i].word(), None) { return joined; }
        let mode = self.rules().units();
        let mut out: Vec<u8> = Vec::new();
        let mut valid = true;
        for p in parts {
            let plain = with_plain_bytes(p, mode, |b| -> Res<()> {
                valid &= !seam(mode, &out, b);
                reserve(self, &mut out, b.len())?;
                out.extend_from_slice(b);
                Ok(())
            });
            if let Some(done) = plain { done?; } else {
                valid = false;
                let piece = match self.text_of(p) {
                    Some(t) => t.bytes().to_vec(),
                    None => self.display_bytes(p, false)?,
                };
                reserve(self, &mut out, piece.len())?;
                out.extend_from_slice(&piece);
            }
            if out.len() > self.text_budget() { return self.oversized("string length"); }
        }
        if valid { cut(self, mode, &out) } else { make(self, &out) }
    }

    /// Append the text or number in `word` to the text in register `on`, in its own buffer: nothing
    /// else refers to that, so nobody sees it change. False, with nothing changed, when
    /// [`Context::join_plain`] has to join them. Register `on` does not own `word`.
    pub(super) fn append_quick(&self, r: &Regs, on: u32, word: Word) -> bool {
        let (held, mode) = (r.word(on), self.rules().units());
        if held.tag != abi::TEXT || held.aux & (abi::TEXT_MODE | abi::TEXT_SYMBOL) != mode { return false; }
        let add = |bytes: &[u8]| -> bool {
            // SAFETY: the register owns the buffer, and counts its owner on.
            let mut buffer = core::mem::ManuallyDrop::new(unsafe { StrCore::from_raw(held.bits as usize as *const u8) });
            if buffer.strong_count() != 1 || buffer.is_cons() || opens_low(mode, bytes)
                || buffer.len().saturating_add(bytes.len()) > self.text_budget() { return false; }
            if buffer.append_in_place(bytes) { return true; }
            let Some(buffer) = buffer.try_grown(bytes, self.text_budget()) else { return false };
            self.pace(buffer.len().saturating_mul(2));
            r.set(on, Value::text(Text { mode, buffer, symbol: false }));
            true
        };
        if let Some(s) = super::Short::of(word) { return s.mode() == mode && add(s.bytes()); }
        if number_tag(word.tag) {
            return self.rules().has(Rules::ADD_FORMATS) && self.with_number_bytes(word, add);
        }
        if word.tag != abi::TEXT || word.aux & (abi::TEXT_MODE | abi::TEXT_SYMBOL) != mode { return false; }
        // SAFETY: the caller owns the word's text until this returns.
        let more = unsafe { super::text_view(word) };
        more.buffer.try_flatten() && add(more.buffer.as_bytes())
    }

    /// Two texts of the module's spelling joined, or a text and a number where addition formats one
    /// ([`Rules::ADD_FORMATS`]). None for anything else.
    pub(super) fn join_plain(&self, a: &Value, b: &Value) -> Option<Res<Value>> {
        let text = |v: &Value| matches!(v.tag(), abi::TEXT | abi::SHORT);
        if !text(a) || !text(b) {
            let formats = (text(a) || text(b)) && self.rules().has(Rules::ADD_FORMATS);
            return if formats { self.concat_words(2, |i| if i == 0 { a.word() } else { b.word() }, None) } else { None };
        }
        let mode = self.rules().units();
        if a.tag() == abi::SHORT || b.tag() == abi::SHORT {
            // A long text stays as it is behind a lazy concatenation.
            if long_text(a.word()) || long_text(b.word()) {
                return self.concat_words(2, |i| if i == 0 { a.word() } else { b.word() }, None);
            }
            return with_plain_bytes(a, mode, |x| with_plain_bytes(b, mode, |y| {
                (!seam(mode, x, y)).then(|| self.join_bytes(mode, x, y))
            })).flatten().flatten();
        }
        let plain = |w: Word| w.aux & (abi::TEXT_MODE | abi::TEXT_SYMBOL) == mode;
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
        let buffer = self.try_storage(|| StrCore::try_concat(x, y))?;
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
        let buffer = self.try_storage(|| {
            StrCore::cons_with(&x.buffer, &y.buffer, || Some(bits)).or_else(|| {
                if !x.buffer.try_flatten() || !y.buffer.try_flatten() { return None; }
                StrCore::try_concat(x.buffer.as_bytes(), y.buffer.as_bytes())
            })
        })?;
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
        self.display_with(v, quoted, true, false)
    }

    /// Inspection spells numeric primitives the same inside and outside containers.
    #[cfg(feature = "aot-lib-numbers")]
    pub(super) fn inspected_scalar(&self, v: &Value) -> Res<Vec<u8>> {
        let bytes = self.display_bytes(v, false)?;
        #[cfg(feature = "aot-bigint")]
        if self.is_big(v) {
            let mut digits = bytes;
            self.push(&mut digits, b'n')?;
            return Ok(digits);
        }
        if v.tag() == abi::NUM && v.word().bits == (-0.0f64).to_bits() { return Ok(b"-0".to_vec()); }
        Ok(bytes)
    }

    fn display_with(&self, v: &Value, quoted: bool, hooks: bool, _own: bool) -> Res<Vec<u8>> {
        let mut show = Show {
            ctx: self, style: self.rules().display(), out: Vec::new(), limit: self.text_budget(), hooks,
            #[cfg(feature = "aot-lib-display")]
            seen: Vec::new(),
            #[cfg(feature = "aot-lib-display")]
            own: _own,
        };
        show.show(v, quoted, 0)?;
        Ok(show.out)
    }

    /// The text that the library gives an object, whatever roles the object has. Its elements have a say in theirs.
    pub(super) fn library_text(&self, v: &Value) -> Res<Value> {
        make(self, &self.display_with(v, false, true, true)?)
    }

    /// The text of a value for an error message: the program's own text hooks never run.
    pub(super) fn display_plain(&self, v: &Value, quoted: bool) -> Res<String> {
        let bytes = self.display_with(v, quoted, false, false)?;
        Ok(String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
    }

    /// The text of a value. `quoted` selects the representation that reads back as a literal.
    /// Byte text that is not UTF-8 loses its invalid bytes; use `display_bytes` to keep them.
    /// The text value a value displays as, as [`Context::display`] spells it.
    pub(super) fn display_text(&self, v: &Value, quoted: bool) -> Res<Value> {
        // Numbers display in ASCII, which reads the same in every unit mode: no check needed.
        if is_number(v) {
            let mode = self.rules().units();
            return self.with_number_bytes(v.word(), |bytes| cut(self, mode, bytes));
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

    /// Read the digits straight from the formatter where the spelling allows it.
    fn with_number_bytes<T>(&self, word: Word, f: impl FnOnce(&[u8]) -> T) -> T {
        if let Some(bytes) = whole_bytes(self, word, &mut IntegerBuffer::default()) { return f(bytes); }
        self.with_shown(|shown| {
            push_shown(self, word, shown);
            f(shown.as_bytes())
        })
    }

    /// The texts and plain numbers of registers `first..first + count` joined into one text, see
    /// [`Context::concat_words`].
    pub(super) fn concat_quick(&self, r: &Regs, first: u32, count: u32, take_into: Option<u32>) -> Option<Res<Value>> {
        // Lining up the arguments can copy the destination into a dying
        // temporary. Discard just that owner. The destination still owns
        // the bytes and the usual count checks all other aliases.
        let head = take_into.filter(|&dst| {
            dst.wrapping_sub(first) >= count && r.word(first).tag == abi::TEXT && r.word(dst) == r.word(first)
        }).unwrap_or(first);
        if head != first { r.set(first, Value::NIL); }
        let result = self.concat_words(count as usize, |i| r.word(if i == 0 { head } else { first + i as u32 }),
            take_into.map(|_| (r, head)));
        // Only a successful join may consume a register. In particular a
        // seam or conversion still needs the entire original argument list.
        if head != first && !matches!(result, Some(Ok(_))) { r.set(first, r.get(head)); }
        result
    }

    /// [`Context::concat_words`] where no room has to be made: behind a text that grows, or for a short result.
    fn concat_direct(&self, mode: u32, count: usize, word: &impl Fn(usize) -> Word, take: Option<(&Regs, u32)>) -> Option<Res<Value>> {
        const MOST_BYTES: usize = 64;
        let write = |room: &mut Room<'_>, from: usize| (from..count).try_for_each(|i| self.write_shown(mode, word(i), room));
        let first = word(0);
        if let (abi::TEXT, Some((r, at))) = (first.tag, take) {
            if first.aux != mode { return None; }
            // SAFETY: the register owns this text, and every other word one of its own.
            let mut head = unsafe { super::text_view(first) };
            return head.buffer.append_with(self.text_budget(), |room| write(room, 1)).then(|| Ok(r.take(at)));
        }
        let mut memory = [const { core::mem::MaybeUninit::uninit() }; MOST_BYTES];
        let mut room = Room::new(&mut memory);
        write(&mut room, 0)?;
        (room.as_bytes().len() <= self.text_budget()).then(|| cut(self, mode, room.as_bytes()))
    }

    /// Write the text or the integer in `word` behind what is there. None when it is something else or does not fit, and
    /// when it could complete a surrogate pair.
    #[inline(always)]
    fn write_shown(&self, mode: u32, word: Word, room: &mut Room<'_>) -> Option<()> {
        if let Some(s) = super::Short::of(word) {
            return if s.mode() != mode || opens_low(mode, s.bytes()) { None } else { room.push(s.bytes()) };
        }
        if number_tag(word.tag) { return room.push(whole_bytes(self, word, &mut IntegerBuffer::default())?); }
        if word.tag != abi::TEXT || word.aux & (abi::TEXT_MODE | abi::TEXT_SYMBOL) != mode { return None; }
        // SAFETY: the caller's word owns its text until this returns.
        let text = unsafe { super::text_view(word) };
        if text.buffer.len() > room.left() || !text.buffer.try_flatten() { return None; }
        let bytes = text.buffer.as_bytes();
        if opens_low(mode, bytes) { None } else { room.push(bytes) }
    }

    /// The texts and plain numbers in `count` words joined into one text, as [`Context::concat`]
    /// joins them but without its copies. A long text at either end, such as one that grows, is not
    /// read at all. None when a word holds anything else, a text of another spelling or a symbol, or
    /// when the halves of a surrogate pair may meet. The words own their texts meanwhile.
    fn concat_words(&self, count: usize, word: impl Fn(usize) -> Word, take: Option<(&Regs, u32)>) -> Option<Res<Value>> {
        enum Part<'a> {
            Text(core::mem::ManuallyDrop<Text>),
            Short(Short),
            Digits(&'a [u8]),
            Number(Word),
        }
        const MOST: usize = 8;
        if !(2..=MOST).contains(&count) { return None; }
        let mode = self.rules().units();
        if let Some(done) = self.concat_direct(mode, count, &word, take) { return Some(done); }
        let mut digits: [IntegerBuffer; MOST] = core::array::from_fn(|_| IntegerBuffer::default());
        let mut parts: [Part<'_>; MOST] = [const { Part::Digits(&[]) }; MOST];
        let mut needs_format = false;
        for (i, buf) in digits.iter_mut().take(count).enumerate() {
            let word = word(i);
            if number_tag(word.tag) {
                parts[i] = match whole_bytes(self, word, buf) {
                    Some(bytes) => Part::Digits(bytes),
                    None => { needs_format = true; Part::Number(word) }
                };
                continue;
            }
            if let Some(s) = super::Short::of(word) {
                if s.mode() != mode || i > 0 && opens_low(mode, s.bytes()) { return None; }
                parts[i] = Part::Short(s);
                continue;
            }
            if word.tag != abi::TEXT || word.aux & (abi::TEXT_MODE | abi::TEXT_SYMBOL) != mode { return None; }
            // SAFETY: the caller's word owns its text until this returns.
            let text = unsafe { super::text_view(word) };
            if i > 0 && mode == UTF16 && edges(&text.buffer).0 { return None; }
            parts[i] = Part::Text(text);
        }
        let prefix = take.filter(|_| match &parts[0] {
            Part::Text(t) => word(0).aux == mode && t.buffer.strong_count() == 1 && parts[1..count].iter().all(|p| {
                !matches!(p, Part::Text(s) if s.buffer.len() > t.buffer.len().max(64))
            }),
            _ => false,
        });
        if prefix.is_none() {
            if let (2, Part::Text(x), Part::Text(y)) = (count, &parts[0], &parts[1]) {
                return self.join_pair(x, y).transpose();
            }
        }
        let long = |i: usize| match &parts[i] {
            Part::Text(t) if t.buffer.len() >= CONS_MIN => Some(&**t),
            _ => None,
        };
        let (from, to, end) = if prefix.is_some() { (1, count, None) }
            else if let Some(t) = long(0) { (1, count, Some(t)) }
            else if let Some(t) = long(count - 1) { (0, count - 1, Some(t)) }
            else { (0, count, None) };
        let join = |shown: &[u8], ends: &[usize]| {
            let mut slices: [&[u8]; MOST] = [&[]; MOST];
            let (mut start, mut total) = (0, 0usize);
            for i in from..to {
                slices[i] = match &parts[i] {
                    Part::Text(t) => {
                        if let Err(status) = self.try_storage(|| t.buffer.try_flatten().then_some(())) { return Some(Err(status)); }
                        t.buffer.as_bytes()
                    }
                    Part::Short(s) => s.bytes(),
                    Part::Digits(bytes) => bytes,
                    Part::Number(_) => {
                        let bytes = &shown[start..ends[i]];
                        start = ends[i];
                        bytes
                    }
                };
                total = total.saturating_add(slices[i].len());
            }
            if total > self.text_budget() { return Some(self.oversized("string length")); }
            if let Some((r, first)) = prefix {
                // SAFETY: the first register still owns this text. No suffix can
                // borrow its bytes since each comes from another owning register.
                let mut head = unsafe { super::text_view(r.word(first)) };
                if head.buffer.len() > self.text_budget() - total { return Some(self.oversized("string length")); }
                let rest = &slices[1..count];
                if head.buffer.append_parts_in_place(rest) { return Some(Ok(r.take(first))); }
                // If spare room is too expensive, leave the original intact
                // for the ordinary join, which can use a rope or an exact fit.
                let buffer = head.buffer.try_grown_parts(rest, self.text_budget())?;
                self.pace(buffer.len().saturating_mul(2));
                return Some(Ok(Value::text(Text { mode, buffer, symbol: false })));
            }
            if to - from == count && total <= abi::SHORT_BYTES {
                let mut all = [0u8; abi::SHORT_BYTES];
                let mut at = 0;
                for s in &slices[..count] { all[at..at + s.len()].copy_from_slice(s); at += s.len(); }
                if let Some(v) = Value::short(mode, &all[..at]) { return Some(Ok(v)); }
            }
            let buffer = match self.try_storage(|| StrCore::try_concat_n(&slices[from..to])) {
                Ok(buffer) => buffer,
                Err(status) => return Some(Err(status)),
            };
            let middle = Text { mode, buffer, symbol: false };
            let Some(end) = end else { return Some(alloc_text(self, middle)) };
            let joined = if from > 0 { self.join_pair(end, &middle) } else { self.join_pair(&middle, end) };
            joined.transpose()
        };
        if !needs_format { return join(&[], &[]); }
        self.with_shown(|shown| {
            let mut ends = [0usize; MOST];
            for i in from..to {
                if let Part::Number(n) = &parts[i] {
                    push_shown(self, *n, shown);
                    ends[i] = shown.len();
                }
            }
            join(shown.as_bytes(), &ends)
        })
    }

    pub(super) fn display(&self, v: &Value, quoted: bool) -> Res<String> {
        let bytes = self.display_bytes(v, quoted)?;
        Ok(String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
    }
}

fn is_number(v: &Value) -> bool { number_tag(v.tag()) }

/// Whether the word holds a text long enough that a concatenation leaves it as it is.
fn long_text(word: Word) -> bool {
    // SAFETY: the caller's word owns its text.
    word.tag == abi::TEXT && unsafe { super::text_view(word) }.buffer.len() >= CONS_MIN
}

/// [`with_plain_bytes`] for a text of which every byte is a unit.
pub(super) fn with_unit_bytes<T>(v: &Value, mode: u32, f: impl FnOnce(&[u8]) -> T) -> Option<T> {
    let word = v.word();
    if word.tag == abi::TEXT {
        // SAFETY: `v` owns its text while it is looked at. `ascii` remembers what it finds.
        let text = unsafe { super::text_view(word) };
        if mode != BYTES && text.buffer.try_flatten() && !text.ascii() { return None; }
        return with_plain_bytes(v, mode, f);
    }
    let short = super::Short::of(word).filter(|s| s.mode() == mode && (mode == BYTES || s.ascii()))?;
    Some(f(short.bytes()))
}

/// Where the character at `at` ends, and whether it is only the first of two smuggled halves: a real character in the
/// reserved block is spelled that way.
#[inline]
fn walk_end(mode: u32, bytes: &[u8], at: usize) -> (usize, bool) {
    use crate::string::index::{CodePoints, Units, Utf16};
    let width = if mode == BYTES || bytes[at].is_ascii() { 1 }
        else if mode == UTF16 { Utf16::width(bytes, at).0 }
        else { CodePoints::width(bytes, at).0 };
    let end = at + width;
    (end, width == 4 && seam(mode, &bytes[at..end], &bytes[end..]))
}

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

/// The same integer digits that `push_shown` would append. Plain keeps the sign of -0.
fn whole_bytes<'a>(ctx: &Context, word: Word, buf: &'a mut IntegerBuffer) -> Option<&'a [u8]> {
    match word.tag {
        abi::INT | abi::INT32 => Some(buf.signed(word.bits as i64).as_bytes()),
        abi::NUM => {
            match ctx.rules().format() {
                abi::NumberFormat::Shortest => {}
                abi::NumberFormat::Plain if word.bits != (-0.0f64).to_bits() => {}
                _ => return None,
            }
            buf.exact(f64::from_bits(word.bits)).map(str::as_bytes)
        }
        _ => None,
    }
}

/// Append how the number in `word` displays.
fn push_shown(ctx: &Context, word: Word, out: &mut String) {
    match word.tag {
        abi::INT | abi::INT32 => number::push_integer(out, word.bits as i64),
        abi::NUM => number::push_number(out, f64::from_bits(word.bits), ctx.rules().format()),
        abi::FLOAT32 => out.push_str(&number::format_float32(f32::from_bits(word.bits as u32), ctx.rules().format())),
        _ => unreachable!(),
    }
}

struct Show<'a> {
    ctx: &'a Context,
    style: DisplayStyle,
    out: Vec<u8>,
    #[cfg(feature = "aot-lib-display")]
    seen: Vec<Value>,
    limit: usize,
    hooks: bool,
    /// The next value has its text from the library.
    #[cfg(feature = "aot-lib-display")]
    own: bool,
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
            #[cfg(feature = "aot-lib-numbers")]
            abi::INT | abi::INT32 | abi::NUM | abi::FLOAT32 => {
                let ctx = self.ctx;
                ctx.with_number_bytes(v.word(), |bytes| self.put(bytes))
            }
            #[cfg(feature = "aot-lib-display")]
            abi::NATIVE if self.style == DisplayStyle::Join => {
                let name = crate::managed::dynamic::library::function_name(self.ctx, v)?;
                self.put(b"function ")?;
                if let Some(name) = self.ctx.text_of(&name) { self.put(name.bytes())?; }
                self.put(b"() { [native code] }")
            }
            abi::NATIVE => {
                let mut s = spell(self.ctx, abi::ON_FUNCTION, "function");
                s.extend_from_slice(b": builtin");
                self.put(&s)
            }
            _ => self.show_ref(v, quoted, depth),
        }
    }

    #[cfg(feature = "aot-lib-display")]
    fn address(v: &Value) -> String {
        format!("0x{:x}", v.word().bits)
    }

    fn show_ref(&mut self, v: &Value, quoted: bool, _depth: u32) -> Res<()> {
        let ctx = self.ctx;
        if let Some(t) = ctx.text_of(v) {
            if self.hooks && !quoted && is_symbol(v) {
                #[cfg(not(feature = "aot-lib-display"))]
                return ctx.raise(UNSUPPORTED);
                #[cfg(feature = "aot-lib-display")]
                {
                    let described = ctx.intrinsic(abi::Intrinsic::SymbolDescription, vec![v.clone()])?;
                    let mut shown = b"Symbol(".to_vec();
                    if let Some(d) = ctx.text_of(&described) { shown.extend_from_slice(d.bytes()); }
                    shown.push(b')');
                    return self.put(&shown);
                }
            }
            return if quoted { self.quote(&t) } else { self.put(t.bytes()) };
        }
        #[cfg(feature = "aot-bigint")]
        if let Some(digits) = ctx.big_text(v) { return self.put(digits.as_bytes()); }
        #[cfg(feature = "aot-lib-display")]
        return self.show_object(v, quoted, _depth);
        #[cfg(not(feature = "aot-lib-display"))]
        {
            // Diagnostics must not replace the pending exception with a
            // formatting error. A missing display service is otherwise fatal.
            if !self.hooks { return self.put(ctx.kind_name(v).as_bytes()); }
            ctx.raise(UNSUPPORTED)
        }
    }
}

#[cfg(feature = "aot-lib-display")]
impl Show<'_> {
    fn show_object(&mut self, v: &Value, quoted: bool, depth: u32) -> Res<()> {
        let ctx = self.ctx;
        let stands = ctx.rules().has(Rules::OBJECT_PRIMITIVES);
        if self.hooks && !quoted && stands && !core::mem::take(&mut self.own) {
            if let Some(given) = ctx.given_primitive(v, "string")? {
                ctx.no_symbols(core::slice::from_ref(&given))?;
                return self.show(&given, false, depth + 1);
            }
        }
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
        if self.hooks && !stands && matches!(kind, Some(abi::OBJECT | abi::CLASS | abi::VALUE | abi::MAP)) {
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
            if !literal && self.style == DisplayStyle::Join {
                if let Some((text, range)) = ctx.source_range(v) { return self.put(&text.bytes()[range]); }
            }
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
}

impl Show<'_> {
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
        if c == 0 && is_number(&v) {
            r.set(a, ctx.display_text(&v, quoted)?);
            return Ok(());
        }
        ctx.no_symbols(core::slice::from_ref(&v))?;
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
    symbol_text(ctx, text_arg(ctx, args, 0)?)
}

/// A symbol from a text whose spelling is already validated.
pub(super) fn symbol_text(ctx: &Context, mut t: Text) -> Res<Value> {
    t.symbol = true;
    alloc_text(ctx, t).map(|symbol| ctx.named_symbol(symbol))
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
    ctx.try_storage(|| Text::new(ctx.rules().units(), &bytes))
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

/// What a search without a position finds of `needle` in `on`, for texts of the module's spelling. None
/// when the general function has to look. Runs no code of the program.
pub(super) fn search_texts(ctx: &Context, id: Intrinsic, on: &Value, needle: &Value) -> Option<Value> {
    use Intrinsic as I;
    let mode = ctx.rules().units();
    with_plain_bytes(on, mode, |h| with_plain_bytes(needle, mode, |n| Some(match id {
        I::TextContains => Value::bool(search::find(h, n).is_some()),
        I::TextStartsWith => Value::bool(h.starts_with(n)),
        I::TextEndsWith => Value::bool(h.ends_with(n)),
        I::TextFind | I::TextFindLast => match if id == I::TextFind { search::find(h, n) } else { search::rfind(h, n) } {
            Some(at) => index_out(ctx, units_in(mode, &h[..at])),
            None => absent(ctx),
        },
        #[cfg(feature = "aot-normalize")]
        I::TextCollate if mode != BYTES => {
            // SAFETY: a text of any other mode is valid UTF-8.
            let [h, n] = [h, n].map(|t| unsafe { core::str::from_utf8_unchecked(t) });
            Value::int(collate::compare(h, n, &collate::Options::default()) as i64)
        }
        _ => return None,
    }))).flatten().flatten()
}

#[cfg(not(feature = "aot-normalize"))]
fn collate(ctx: &Context, _: &[Value]) -> Res<Value> {
    ctx.detail(UNSUPPORTED, "the order of texts for people needs the aot-normalize runtime feature")
}

#[cfg(feature = "aot-normalize")]
fn collate(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (a, b) = (text_arg(ctx, args, 0)?, text_arg(ctx, args, 1)?);
    let mut options = collate::Options::default();
    if let Some(given) = opt(args, 3) {
        let read = |name: &str| ctx.get(given, &ctx.new_text(name)?);
        let named = |name: &str, names: &[&str]| -> Res<Option<usize>> {
            let v = read(name)?;
            if v.is_nil() { return Ok(None); }
            let shown = ctx.display(&v, false)?;
            names.iter().position(|n| *n == shown).map_or_else(|| ctx.raise(BOUNDS), |i| Ok(Some(i)))
        };
        if let Some(i) = named("sensitivity", &["base", "accent", "case", "variant"])? { (options.marks, options.case) = (i & 1 != 0, i & 2 != 0); }
        options.numeric = ctx.truthy(&read("numeric")?)?;
        options.upper_first = named("caseFirst", &["false", "lower", "upper"])? == Some(2);
        options.ignore_punctuation = ctx.truthy(&read("ignorePunctuation")?)?;
    }
    let whole = |t: &Text| t.str().map(String::from).unwrap_or_else(|| String::from_utf8_lossy(t.bytes()).into_owned());
    Ok(Value::int(collate::compare(&whole(&a), &whole(&b), &options) as i64))
}

/// The text functions on plain texts whose answer needs no copy of an argument. None leaves the call
/// to the general functions, which give the same.
#[cfg_attr(feature = "aot-specialize", inline(always))]
fn quick_text(ctx: &Context, id: Intrinsic, args: &[Value]) -> Option<Res<Value>> {
    use Intrinsic as I;
    let mode = ctx.rules().units();
    let on = args.first()?;
    let ends_at = |n: usize| args.get(n..).unwrap_or(&[]).iter().all(Value::is_nil);
    match id {
        I::TextContains | I::TextStartsWith | I::TextEndsWith | I::TextFind | I::TextFindLast | I::TextCollate if ends_at(2) =>
            search_texts(ctx, id, on, args.get(1)?).map(Ok),
        I::TextSlice | I::TextBetween | I::TextSubstring | I::TextSubstringBack | I::TextCharAt | I::TextAt => with_unit_bytes(on, mode, |bytes| -> Res<Value> {
            Ok(match taken(ctx, id, args, bytes.len())? {
                None => Value::NIL,
                Some((from, to)) if to - from == bytes.len() => on.clone(),
                Some((from, to)) => cut(ctx, mode, &bytes[from..to])?,
            })
        }),
        I::TextLower | I::TextUpper if on.tag() == abi::SHORT => {
            let short = Short::of(on.word()).filter(|s| s.mode() == mode && (mode == BYTES || s.ascii()))?;
            Some(Ok(short.cased(id == I::TextLower)))
        }
        I::TextLower | I::TextUpper => with_unit_bytes(on, mode, |bytes| {
            // Without an early end, many bytes are looked at together.
            let changes = if id == I::TextLower { bytes.iter().fold(false, |any, b| any | b.is_ascii_uppercase()) }
                else { bytes.iter().fold(false, |any, b| any | b.is_ascii_lowercase()) };
            if !changes { return Ok(on.clone()); }
            filled(ctx, mode, bytes.len(), |out| {
                out.copy_from_slice(bytes);
                if id == I::TextLower { out.make_ascii_lowercase() } else { out.make_ascii_uppercase() }
            })
        }),
        I::TextRepeat => {
            let n = args.get(1)?.as_index().and_then(|n| usize::try_from(n).ok())?;
            with_plain_bytes(on, mode, |bytes| {
                let total = bytes.len().checked_mul(n).filter(|&total| total <= ctx.text_budget() && !opens_low(mode, bytes))?;
                Some(if n == 1 { Ok(on.clone()) } else { filled(ctx, mode, total, |out| repeated(bytes, out)) })
            }).flatten()
        }
        I::TextPadStart | I::TextPadEnd => {
            let width = usize::try_from(args.get(1)?.as_index()?.max(0)).ok().filter(|&n| n <= ctx.text_budget())?;
            with_unit_bytes(on, mode, |bytes| {
                let pad = |with: &[u8]| {
                    if width <= bytes.len() || with.is_empty() { return Ok(on.clone()); }
                    let need = width - bytes.len();
                    filled(ctx, mode, width, |out| {
                        let (pads, own) = if id == I::TextPadStart { (0, need) } else { (bytes.len(), 0) };
                        repeated(with, &mut out[pads..pads + need]);
                        out[own..own + bytes.len()].copy_from_slice(bytes);
                    })
                };
                match opt(args, 2) {
                    None => Some(pad(b" ")),
                    Some(with) => with_unit_bytes(with, mode, pad),
                }
            }).flatten()
        }
        I::TextTrim | I::TextTrimStart | I::TextTrimEnd if ends_at(1) => with_unit_bytes(on, mode, |bytes| {
            let (mut from, mut to) = (0, bytes.len());
            while id != I::TextTrimEnd && from < to && is_space_byte(bytes[from]) { from += 1; }
            while id != I::TextTrimStart && from < to && is_space_byte(bytes[to - 1]) { to -= 1; }
            if to - from == bytes.len() { Ok(on.clone()) } else { cut(ctx, mode, &bytes[from..to]) }
        }),
        _ => None,
    }
}

/// A text of `len` bytes that `fill` writes, which are valid in the spelling `mode`.
fn filled(ctx: &Context, mode: u32, len: usize, fill: impl Fn(&mut [u8])) -> Res<Value> {
    let mut short = [0u8; abi::SHORT_BYTES];
    if let Some(out) = short.get_mut(..len) {
        fill(out);
        if let Some(v) = Value::short(mode, out) { return Ok(v); }
    }
    let buffer = ctx.try_storage(|| StrCore::try_filled(len, &fill))?;
    alloc_text(ctx, Text { mode, buffer, symbol: false })
}

/// Fill `out` with `piece`, which is not empty, again and again.
fn repeated(piece: &[u8], out: &mut [u8]) {
    match piece {
        [] => {}
        [one] => out.fill(*one),
        _ => for part in out.chunks_mut(piece.len()) { part.copy_from_slice(&piece[..part.len()]); }
    }
}

/// What the method `id` of the library does with the text `args[0]`, where that runs no code of the program: with plain
/// texts and numbers as the others. None with nothing done when the general function has to look.
pub(super) fn method(ctx: &Context, id: Intrinsic, args: &[Value]) -> Option<Res<Value>> {
    use Intrinsic as I;
    let rest = args.get(1..)?;
    match id {
        I::TextConcat => {
            let direct = |v: &Value| is_number(v) || matches!(v.tag(), abi::SHORT | abi::TEXT) && !is_symbol(v);
            args.iter().all(direct).then(|| ctx.concat(args))
        }
        #[cfg(feature = "aot-regex")]
        I::PatternSplit => split_plain(ctx, &args[0], rest.first()?, usize::MAX).map(|all| all.and_then(|all| library::sequence(ctx, all))),
        #[cfg(feature = "aot-regex")]
        I::PatternReplace | I::PatternReplaceAll => replace_plain(ctx, &args[0], rest.first()?, rest.get(1)?, id == I::PatternReplaceAll),
        // A padding is a text, all else are numbers.
        _ if rest.iter().take(if matches!(id, I::TextPadStart | I::TextPadEnd) { 1 } else { 2 }).all(|v| v.is_nil() || is_number(v)) =>
            quick_text(ctx, id, args),
        _ => None,
    }
}

/// The unit or character of the text `args[0]` at `args[1]`, where that is a number and there is one.
pub(super) fn unit_in(ctx: &Context, id: Intrinsic, args: &[Value]) -> Option<Value> {
    if !is_number(args.get(1)?) || !matches!(args[0].tag(), abi::SHORT | abi::TEXT) || is_symbol(&args[0]) { return None; }
    if id == Intrinsic::TextUnitAt { unit_at(ctx, args) } else { code_point_at(ctx, args) }.ok()
}

/// As [`method`] for the number `args[0]`.
pub(super) fn number_method(ctx: &Context, id: Intrinsic, args: &[Value]) -> Option<Res<Value>> {
    if args.len() > 2 || !args.iter().skip(1).all(|v| v.is_nil() || is_number(v)) { return None; }
    match id {
        Intrinsic::NumberToRadix => Some(to_radix(ctx, args)),
        Intrinsic::NumberToFixed => Some(to_fixed(ctx, args)),
        _ => None,
    }
}

/// Whether a needle can match a part of a character: half a surrogate pair.
#[cfg(feature = "aot-regex")]
fn halves(mode: u32, bytes: &[u8]) -> bool { mode == UTF16 && bytes.contains(&lumen_common::smuggle::LEAD) }

/// The first `most` pieces of the text `on` between the texts `sep`, which matches itself. None when
/// a pattern has to find them.
#[cfg(feature = "aot-regex")]
pub(super) fn split_plain(ctx: &Context, on: &Value, sep: &Value, most: usize) -> Option<Res<Vec<Value>>> {
    let mode = ctx.rules().units();
    with_plain_bytes(on, mode, |h| with_plain_bytes(sep, mode, |s| {
        if halves(mode, s) || s.is_empty() && mode != BYTES && !h.is_ascii() { return None; }
        let mut out = Vec::new();
        Some(split_into(ctx, mode, h, s, most, &mut out).map(|()| out))
    })).flatten().flatten()
}

#[cfg(feature = "aot-regex")]
fn split_into(ctx: &Context, mode: u32, h: &[u8], s: &[u8], most: usize, out: &mut Vec<Value>) -> Res<()> {
    if s.is_empty() {
        reserve(ctx, out, h.len().min(most))?;
        for unit in h.chunks(1).take(most) { out.push(cut(ctx, mode, unit)?); }
        return Ok(());
    }
    let mut from = 0;
    while out.len() < most {
        let Some(at) = search::find_from(h, s, from) else { return ctx.push(out, cut(ctx, mode, &h[from..])?) };
        ctx.push(out, cut(ctx, mode, &h[from..at])?)?;
        from = at + s.len();
    }
    Ok(())
}

/// The text `on` with `to` for the first `from` in it, or for `every` one, where both stand for
/// themselves. None when a pattern or a template has to be read.
#[cfg(feature = "aot-regex")]
pub(super) fn replace_plain(ctx: &Context, on: &Value, from: &Value, to: &Value, every: bool) -> Option<Res<Value>> {
    let mode = ctx.rules().units();
    with_plain_bytes(on, mode, |h| with_plain_bytes(from, mode, |f| with_plain_bytes(to, mode, |t| {
        if f.is_empty() || t.contains(&b'$') || [h, f, t].iter().any(|b| halves(mode, b)) { return None; }
        let mut hits = Vec::new();
        let mut next = search::find(h, f);
        while let Some(at) = next {
            if let Err(status) = ctx.try_storage(|| hits.try_reserve(1).ok()) { return Some(Err(status)); }
            hits.push(at);
            next = if every { search::find_from(h, f, at + f.len()) } else { None };
        }
        if hits.is_empty() { return Some(Ok(on.clone())); }
        let kept = h.len() - hits.len() * f.len();
        let total = t.len().checked_mul(hits.len())?.checked_add(kept).filter(|&n| n <= ctx.text_budget())?;
        let buffer = ctx.try_storage(|| StrCore::try_filled(total, |out| {
            let (mut done, mut at) = (0, 0);
            let mut put = |piece: &[u8]| {
                out[at..at + piece.len()].copy_from_slice(piece);
                at += piece.len();
            };
            for &hit in &hits {
                put(&h[done..hit]);
                put(t);
                done = hit + f.len();
            }
            put(&h[done..]);
        }));
        Some(buffer.and_then(|buffer| alloc_text(ctx, Text { mode, buffer, symbol: false })))
    }))).flatten().flatten().flatten()
}

#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn text_intrinsic(ctx: &Context, id: Intrinsic, args: &[Value]) -> Option<Res<Value>> {
    use Intrinsic as I;
    if let Some(done) = quick_text(ctx, id, args) { return Some(done); }
    Some(match id {
        I::TextAddend => match args.first() {
            Some(v) if is_number(v) || v.is_text() && !is_symbol(v) => Ok(v.clone()),
            Some(v) => ctx.new_text("").and_then(|empty| ctx.arith(crate::bytecode::ArithOp::Add as u32, &empty, v)),
            None => return None,
        },
        I::TextUnitAt => unit_at(ctx, args),
        I::TextFromUnits => from_units(ctx, args),
        I::TextSlice | I::TextBetween | I::TextSubstring | I::TextSubstringBack | I::TextCharAt | I::TextAt => part(ctx, id, args),
        I::TextSliceInclusive => slice_inclusive(ctx, args),
        I::TextFind => find(ctx, args, false),
        I::TextFindLast => find(ctx, args, true),
        I::TextContains => contains(ctx, args),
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
        I::TextCollate => collate(ctx, args),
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
        if s.mode() != mode || mode != BYTES && !s.ascii() { return None; }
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

/// The units that the call `id` takes out of a text of `len` units, or None for no text at all.
fn taken(ctx: &Context, id: Intrinsic, args: &[Value], len: usize) -> Res<Option<(usize, usize)>> {
    use Intrinsic as I;
    Ok(match id {
        I::TextSlice => Some(span(ctx, len, opt_int(ctx, args, 1)?, opt_int(ctx, args, 2)?)),
        I::TextBetween => {
            let a = opt_int(ctx, args, 1)?.unwrap_or(0).clamp(0, len as i64) as usize;
            let b = opt_int(ctx, args, 2)?.unwrap_or(len as i64).clamp(0, len as i64) as usize;
            Some((a.min(b), a.max(b)))
        }
        I::TextSubstring | I::TextSubstringBack => {
            let start = opt_int(ctx, args, 1)?.unwrap_or(base(ctx)).saturating_sub(base(ctx));
            let start = if id == I::TextSubstringBack && start < 0 { start.saturating_add(len as i64) } else { start };
            let start = start.clamp(0, len as i64) as usize;
            let end = match opt_int(ctx, args, 2)? {
                Some(n) if n <= 0 => start,
                Some(n) => start.saturating_add(usize::try_from(n).unwrap_or(usize::MAX)).min(len),
                None => len,
            };
            Some((start, end))
        }
        I::TextCharAt => {
            let at = usize::try_from(opt_int(ctx, args, 1)?.unwrap_or(0)).ok().filter(|&p| p < len);
            Some(at.map_or((0, 0), |p| (p, p + 1)))
        }
        _ => {
            let mut i = opt_int(ctx, args, 1)?.unwrap_or(base(ctx));
            if i < 0 && ctx.rules().has(Rules::RANGES_FROM_END) { i += len as i64; }
            position(ctx, i, len).map(|p| (p, p + 1))
        }
    })
}

fn part(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    match taken(ctx, id, args, t.units())? {
        Some((from, to)) => make(ctx, &t.slice(from, to)),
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

fn slice_inclusive(ctx: &Context, args: &[Value]) -> Res<Value> {
    let t = text_arg(ctx, args, 0)?;
    let (from, to) = inclusive(ctx, t.units(), opt_int(ctx, args, 1)?, opt_int(ctx, args, 2)?);
    make(ctx, &t.slice(from, to))
}

fn contains(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (h, n) = (text_arg(ctx, args, 0)?, needle_arg(ctx, args)?);
    let from = opt_int(ctx, args, 2)?.map_or(0, |i| h.locate(gap(ctx, h.units(), i)).0);
    Ok(Value::bool(search::find_from(h.bytes(), n.bytes(), from).is_some()))
}

fn find(ctx: &Context, args: &[Value], last: bool) -> Res<Value> {
    let (h, n) = (text_arg(ctx, args, 0)?, text_arg(ctx, args, 1)?);
    let start = match opt(args, 2) {
        // What is no number leaves the end where it is.
        Some(v) if last => Some(ctx.to_num(v)?).filter(|at| !at.is_nan()).map(|at| at as i64),
        _ => opt_int(ctx, args, 2)?,
    };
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
    ctx.try_storage(|| {
        spans.clear();
        ranges(t.bytes(), sep.bytes(), limit, &mut spans)
    })?;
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
            ctx.try_storage(|| spans.try_reserve(1).ok())?;
            spans.push((i, bytes.len()));
            break;
        }
        let start = i;
        while i < bytes.len() && !step(i).1 { i += step(i).0; }
        ctx.try_storage(|| spans.try_reserve(1).ok())?;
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
        ctx.try_storage(|| spans.try_reserve(1).ok())?;
        spans.push((start, if keep { i + width } else { i }));
        i += width;
        start = i;
    }
    if start < bytes.len() {
        ctx.try_storage(|| spans.try_reserve(1).ok())?;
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
    let sep_bytes = sep.as_ref().map_or(separator(ctx), |s| s.bytes());
    let strict = super::library::strict_calls(ctx);
    let whole = !strict || (opt(args, 2).is_none() && opt(args, 3).is_none());
    if whole && sep.as_ref().is_none_or(|s| s.mode == mode) && !opens_low(mode, sep_bytes) {
        if let Some(joined) = join_plain(ctx, &items, sep_bytes)? { return Ok(joined); }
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
    let buffer = ctx.try_storage(|| StrCore::try_concat_n(&parts))?;
    alloc_text(ctx, Text { mode, buffer, symbol: false })
}

/// The elements of `items` joined by `sep` when each is a plain text, a number or, where that shows as nothing, an empty
/// value. None leaves the join and its errors to the caller.
fn join_plain(ctx: &Context, items: &Value, sep: &[u8]) -> Res<Option<Value>> {
    let (mode, budget) = (ctx.rules().units(), ctx.text_budget());
    match with_sequence(ctx, items, |all| join_texts(all, sep, mode, budget))? {
        Some(Some(buffer)) => return alloc_text(ctx, Text { mode, buffer, symbol: false }).map(Some),
        Some(None) => return ctx.exhausted(),
        None => {}
    }
    let empties = ctx.rules().display() == DisplayStyle::Join;
    let shown = with_sequence(ctx, items, |all| join_shown(ctx, all, sep, mode, empties))?;
    shown.map(|bytes| cut(ctx, mode, &bytes)).transpose()
}

/// [`join_plain`] with the text `sep` between the elements, or with what stands there when none is given.
pub(super) fn join_with(ctx: &Context, items: &Value, sep: Option<&Value>) -> Option<Res<Value>> {
    let mode = ctx.rules().units();
    let join = |sep: &[u8]| if opens_low(mode, sep) { None } else { join_plain(ctx, items, sep).transpose() };
    match sep {
        None => join(separator(ctx)),
        Some(sep) => with_plain_bytes(sep, mode, join).flatten(),
    }
}

/// What a join without a separator puts between the elements.
fn separator(ctx: &Context) -> &'static [u8] { if ctx.rules().display() == DisplayStyle::Join { b"," } else { b"" } }

/// `all` joined by `sep` when every one is a plain text of the spelling `mode`, a number or, with
/// `empties`, an empty value, which shows as nothing. None leaves the join and its errors to the caller.
fn join_shown(ctx: &Context, all: &[Value], sep: &[u8], mode: u32, empties: bool) -> Option<Vec<u8>> {
    let budget = ctx.text_budget();
    ctx.with_shown(|shown| {
        let mut out: Vec<u8> = Vec::new();
        let mut put = |bytes: &[u8]| {
            if out.len() + bytes.len() > budget || out.try_reserve(bytes.len()).is_err() { return false; }
            out.extend_from_slice(bytes);
            true
        };
        for (i, v) in all.iter().enumerate() {
            if i > 0 && !put(sep) { return None; }
            let done = if number_tag(v.tag()) {
                match whole_bytes(ctx, v.word(), &mut IntegerBuffer::default()) {
                    Some(bytes) => put(bytes),
                    None => {
                        shown.clear();
                        push_shown(ctx, v.word(), shown);
                        put(shown.as_bytes())
                    }
                }
            } else if v.is_empty() {
                empties
            } else {
                with_plain_bytes(v, mode, |bytes| !opens_low(mode, bytes) && put(bytes)) == Some(true)
            };
            if !done { return None; }
        }
        Some(out)
    })
}

/// `all` joined by `sep` when every one is a text of the spelling `mode` and the result is within
/// `budget`, or None. Some(None) when memory ran out.
fn join_texts(all: &[Value], sep: &[u8], mode: u32, budget: usize) -> Option<Option<crate::string::StrCore>> {
    let mut total = sep.len().saturating_mul(all.len().saturating_sub(1));
    for v in all {
        let word = v.word();
        if let Some(s) = super::Short::of(word) {
            if s.mode() != mode || opens_low(mode, s.bytes()) { return None; }
            total = total.saturating_add(s.bytes().len());
            continue;
        }
        if word.tag != abi::TEXT || word.aux & (abi::TEXT_MODE | abi::TEXT_SYMBOL) != mode { return None; }
        // SAFETY: the borrowed sequence owns its texts.
        let text = unsafe { super::text_view(word) };
        if !text.buffer.try_flatten() { return Some(None); }
        if opens_low(mode, text.buffer.as_bytes()) { return None; }
        total = total.saturating_add(text.buffer.len());
    }
    if total > budget { return None; }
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

fn trimmed<'a>(ctx: &Context, t: &'a Text, set: Option<&[u32]>, front: bool, back: bool) -> &'a [u8] {
    match t.str() {
        Some(s) => {
            let marks = ctx.rules().has(Rules::MARK_IS_SPACE);
            let pred = |c: char| match set {
                None => c == ' ' || if marks { space_or_mark(c) } else { c.is_whitespace() },
                Some(cs) => cs.contains(&(c as u32)),
            };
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
    let set = if ctx.rules().has(Rules::TRIMS_SPACE_ONLY) { None } else { opt_text(ctx, args, 1)? };
    let set = set.map(|c| cps(ctx, &c)).transpose()?;
    make(ctx, trimmed(ctx, &t, set.as_deref(), front, back))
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
    let width = usize::try_from(ctx.to_int(&arg(args, 1))?.max(0)).unwrap_or(usize::MAX);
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

/// Text of the unit mode `mode` as the world outside gets it.
pub(super) fn outside(mode: u32, bytes: &[u8]) -> alloc::borrow::Cow<'_, [u8]> {
    use alloc::borrow::Cow;
    // Whatever has a spelling of its own inside starts with this byte.
    if !bytes.contains(&lumen_common::smuggle::LEAD) { return Cow::Borrowed(bytes); }
    let told = match core::str::from_utf8(bytes) {
        Ok(text) if mode == UTF16 => smuggle::well_formed(text),
        Ok(text) if mode == CODE_POINTS => smuggle::unescape_text(text),
        _ => return Cow::Borrowed(bytes),
    };
    match told { Cow::Borrowed(s) => Cow::Borrowed(s.as_bytes()), Cow::Owned(s) => Cow::Owned(s.into_bytes()) }
}

/// The order of two texts by their units.
pub(super) fn order(a: &Text, b: &Text) -> Ordering {
    match (a.str(), b.str()) {
        (Some(x), Some(y)) => order_units(a.mode, x, y),
        _ => a.bytes().cmp(b.bytes()),
    }
}

pub(super) fn order_units(mode: u32, a: &str, b: &str) -> Ordering {
    match mode {
        UTF16 => smuggle::cmp_utf16(a, b),
        CODE_POINTS => smuggle::cmp_code_points(a, b),
        _ => a.as_bytes().cmp(b.as_bytes()),
    }
}

/// Whether [`plain_order`] knows the order of the value and others like it.
pub(super) fn ordered_text(ctx: &Context, v: &Value) -> bool { with_plain_bytes(v, ctx.rules().units(), |_| ()).is_some() }

/// [`order`] of two texts of the unit mode of the module that lie whole. None for anything else.
pub(super) fn plain_order(ctx: &Context, a: &Value, b: &Value) -> Option<Ordering> {
    let mode = ctx.rules().units();
    with_plain_bytes(a, mode, |x| with_plain_bytes(b, mode, |y| {
        if mode == BYTES { return x.cmp(y); }
        // SAFETY: a text of any other mode is valid UTF-8.
        let [x, y] = [x, y].map(|t| unsafe { core::str::from_utf8_unchecked(t) });
        order_units(mode, x, y)
    }))?
}

fn compare(ctx: &Context, args: &[Value]) -> Res<Value> {
    Ok(Value::int(order(&text_arg(ctx, args, 0)?, &text_arg(ctx, args, 1)?) as i64))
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
    let text = ctx.try_storage(|| Text::new(ctx.rules().units(), bytes))?;
    Ok(text.slice(0, p).into_owned())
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
                        let mut bytes = Vec::new();
                        let first = base(ctx);
                        let expanded = luapat::expand_repl(&matcher, l.bytes(), s, e, |piece| match piece {
                            ReplPiece::Lit(b) => bytes.extend_from_slice(b),
                            ReplPiece::Capture(Capture::Str(a, b)) => bytes.extend_from_slice(&src[a..b]),
                            ReplPiece::Capture(Capture::Position(p)) => {
                                bytes.extend_from_slice((t.unit_of_byte(p) as i64 + first).to_string().as_bytes());
                            }
                        });
                        if let Err(e) = expanded { return pattern_error(ctx, e); }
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
        Some(d) if (0..=MOST_DIGITS).contains(&d) => Ok(Some(d as usize)),
        Some(_) => ctx.raise(abi::DOMAIN),
    }
}

/// See [`Intrinsic::NumberToFixed`].
const MOST_DIGITS: i64 = 100;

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
    let digits = if n.is_finite() { digits_arg(ctx, args, 1)? } else { opt_int(ctx, args, 1)?.map(|_| 0) };
    number_text(ctx, number::to_exponential(n, digits, ctx.rules().format()))
}

fn to_precision(ctx: &Context, args: &[Value]) -> Res<Value> {
    let n = ctx.to_num(&arg(args, 0))?;
    let format = ctx.rules().format();
    if !n.is_finite() {
        opt_int(ctx, args, 1)?;
        return number_text(ctx, number::format_number(n, format));
    }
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
    let mode = ctx.rules().units();
    let whole = if radix == 10 { None } else { v.as_index() };
    if let Some(n) = whole { return cut(ctx, mode, number::radix_digits(n, radix as u32, &mut [0; 65])); }
    if radix != 10 { return number_text(ctx, number::to_radix(ctx.to_num(&v)?, radix as u32, format)); }
    if is_number(&v) { return ctx.with_number_bytes(v.word(), |bytes| cut(ctx, mode, bytes)); }
    number_text(ctx, number::format_number(ctx.to_num(&v)?, format))
}

fn no_number(ctx: &Context) -> Res<Value> {
    let rules = ctx.rules();
    if rules.has(Rules::COERCES_TO_NUMBER) { Ok(Value::num(f64::NAN)) }
    else if rules.has(Rules::MISSING_THROWS) { ctx.raise(abi::DOMAIN) }
    else { Ok(Value::NIL) }
}

/// The number that the conversion `id` reads in `v`, a text of ASCII characters. None where it spells none and for
/// all that the general function has to look at.
pub(super) fn read_number(ctx: &Context, id: Intrinsic, v: &Value, radix: Option<&Value>) -> Option<f64> {
    use Intrinsic as I;
    let rules = ctx.rules();
    // Where these differ, the general function gives an integer.
    if id == I::ParseInteger && !rules.has(Rules::PARSES_PREFIXES) { return None; }
    let radix = match radix.filter(|r| !r.is_nil()) {
        None => 0,
        Some(r) => r.as_index().filter(|_| id == I::ParseInteger).and_then(|r| u32::try_from(r).ok())?,
    };
    with_unit_bytes(v, rules.units(), |bytes| {
        if matches!(radix, 0 | 10) && (1..=15).contains(&bytes.len()) && bytes.iter().all(u8::is_ascii_digit) {
            return Some(bytes.iter().fold(0, |n, &c| n * 10 + u64::from(c - b'0')) as f64);
        }
        let s = core::str::from_utf8(bytes).ok()?;
        match id {
            I::ParseInteger => number::parse_integer(s, radix, true),
            I::ParseNumber => number::read(s, rules),
            I::NumberOf => number::converted(s, rules),
            _ => None,
        }
    }).flatten()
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
    match as_str(&t).and_then(|s| number::read(s, ctx.rules())) {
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

#[cfg(test)]
mod plain_tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;
    use Intrinsic as I;

    fn rules() -> Rules {
        Rules::new(crate::aot_abi::ZERO_BASED, UTF16, abi::NumberFormat::Shortest)
            .with(Rules::ADD_TEXT).with(Rules::ADD_FORMATS).with(Rules::DOUBLE_NUMBERS).with(Rules::RANGES_FROM_END)
    }

    fn shown(ctx: &Context, v: &Value) -> String { ctx.display(v, false).unwrap() }

    #[test]
    fn others_get_real_characters() {
        let half = smuggle::smuggle(0xd83d).to_string();
        let last = smuggle::utf16_text("\u{10ffff}").into_owned();
        for (mode, text, told) in [
            (UTF16, format!("a{half}{last}\n"), "a\u{fffd}\u{10ffff}\n".to_string()), (UTF16, "\u{f4}\u{1f642}".into(), "\u{f4}\u{1f642}".into()),
            (CODE_POINTS, smuggle::escape_text("x\u{10f000}").into_owned(), "x\u{10f000}".into()), (CODE_POINTS, half.clone(), half),
        ] {
            assert_eq!(*outside(mode, text.as_bytes()), *told.as_bytes());
        }
        assert_eq!(*outside(BYTES, &[0xf4, 0xff]), [0xf4, 0xff]);
        assert_eq!(*outside(UTF16, &[0xf4, 0xff]), [0xf4, 0xff]);
    }

    #[test]
    fn numbers_read_at_once_are_those_of_the_general_functions() {
        use crate::managed::dynamic::image::tests::with_names;
        let texts = ["0", "7", "0042", "123456789012345", "1234567890123456789", "12.5", "-3", "-0", " 8\n", "", " ", "1e3", "0x1f", "12px", "px", "z",
            "\u{a0}5", "5\u{e9}", "Infinity", "NaN", "1_0", "0b11"];
        let base = Rules::new(crate::aot_abi::ZERO_BASED, UTF16, abi::NumberFormat::Shortest).with(Rules::DOUBLE_NUMBERS);
        for rules in [base, base.with(Rules::COERCES_TO_NUMBER).with(Rules::PARSES_PREFIXES).with(Rules::MARK_IS_SPACE)] {
            with_names(rules, &[], |ctx| for text in texts {
                let v = ctx.new_text(text).unwrap();
                for (id, radix) in [(Intrinsic::NumberOf, None), (Intrinsic::ParseNumber, None), (Intrinsic::ParseInteger, None)].into_iter()
                    .chain([0, 2, 10, 16, 36, 37, -1].map(|r| (Intrinsic::ParseInteger, Some(Value::num(f64::from(r)))))) {
                    let args: Vec<Value> = [v.clone()].into_iter().chain(radix.clone()).collect();
                    let Some(n) = read_number(ctx, id, &v, radix.as_ref()) else { continue };
                    let general = if id == Intrinsic::NumberOf { ctx.dispatch(id, args) } else { text_intrinsic(ctx, id, &args).unwrap() }.unwrap();
                    assert_eq!(general.as_num().map(f64::to_bits), Some(n.to_bits()), "{text:?} {id:?} {radix:?}");
                }
            });
        }
        with_names(base.with(Rules::COERCES_TO_NUMBER), &[], |ctx| {
            let read = |text: &str| read_number(ctx, Intrinsic::NumberOf, &ctx.new_text(text).unwrap(), None);
            assert_eq!(["42", " 1.5 ", "", "x"].map(read), [Some(42.0), Some(1.5), Some(0.0), None]);
            assert_eq!(read_number(ctx, Intrinsic::NumberOf, &Value::int(3), None), None);
        });
    }

    #[test]
    fn methods_without_a_call_give_what_the_general_functions_give() {
        let both = crate::kind::Kinds::of(&[abi::ON_TEXT, abi::ON_LIST, abi::ON_NUMBER]);
        let halves = [0xd83d, 0xde00].map(|unit| smuggle::smuggle(unit).to_string());
        let others = Rules::new(crate::aot_abi::ZERO_BASED, UTF16, abi::NumberFormat::Shortest).with(Rules::DOUBLE_NUMBERS);
        for rules in [rules(), others] {
            with_names(rules, &[], |ctx| {
                let text = |s: &str| ctx.new_text(s).unwrap();
                let texts = ["", "a", "Some words", "caf\u{e9}", "\u{1f600}b", &halves[0], &halves[1], "exactly", "exactly8"];
                let numbers = [-3.0, -0.0, 0.0, 1.0, 2.0, 7.0, 12.0, 1.5, f64::NAN, f64::INFINITY];
                let check = |id: I, args: &[Value], general: Res<Value>| {
                    let Some(quick) = ctx.method(id, both, args) else { return 0 };
                    let words: Vec<_> = args.iter().map(|v| shown(ctx, v)).collect();
                    match (quick, general) {
                        (Ok(quick), Ok(general)) => assert_eq!((quick.tag(), shown(ctx, &quick)), (general.tag(), shown(ctx, &general)), "{} {words:?}", id as u32),
                        (quick, general) => assert_eq!(quick.is_err(), general.is_err(), "{} {words:?}", id as u32),
                    }
                    1
                };
                let mut done = 0;
                for on in texts {
                    let on = text(on);
                    for n in numbers {
                        let two = [on.clone(), Value::num(n)];
                        done += check(I::TextRepeat, &two, repeat(ctx, &two));
                        for id in [I::TextSlice, I::TextBetween, I::TextCharAt, I::TextAt, I::TextSubstring, I::TextSubstringBack] { done += check(id, &two, part(ctx, id, &two)); }
                        for (id, front) in [(I::TextPadStart, true), (I::TextPadEnd, false)] {
                            done += check(id, &two, pad(ctx, &two, front, false));
                            for with in texts {
                                let three = [on.clone(), Value::num(n), text(with)];
                                done += check(id, &three, pad(ctx, &three, front, false));
                            }
                        }
                        for m in numbers {
                            let three = [on.clone(), Value::num(n), Value::num(m)];
                            for id in [I::TextSlice, I::TextBetween, I::TextSubstring, I::TextSubstringBack] { done += check(id, &three, part(ctx, id, &three)); }
                        }
                    }
                    for needle in texts {
                        let two = [on.clone(), text(needle)];
                        done += check(I::TextFindLast, &two, find(ctx, &two, true));
                        done += check(I::TextConcat, &two, ctx.concat(&two));
                    }
                }
                assert!(done > 2500, "{done}");
                // Something that is no text or number can run code, and a symbol is no text.
                let name = to_symbol(ctx, &[text("x")]).unwrap();
                let object = ctx.new_object_with(abi::OBJECT, &Value::NULL).unwrap();
                for id in [I::TextSlice, I::TextRepeat, I::TextConcat, I::TextPadStart, I::TextAt] {
                    assert!(ctx.method(id, both, &[name.clone(), Value::num(1.0)]).is_none());
                    assert!(ctx.method(id, both, &[text("a"), object.clone()]).is_none());
                    assert!(ctx.method(id, crate::kind::Kinds::of(&[abi::ON_LIST]), &[text("a"), Value::num(1.0)]).is_none());
                }
            });
        }
    }

    #[test]
    fn numbers_and_lists_show_without_a_call() {
        with_names(rules(), &[], |ctx| {
            let all = crate::kind::Kinds::of(&[abi::ON_LIST, abi::ON_NUMBER]);
            let show = |id: I, args: &[Value]| ctx.method(id, all, args).map(|v| shown(ctx, &v.unwrap()));
            for (n, radix, told) in [(255.0, 16.0, "ff"), (-255.0, 2.0, "-11111111"), (-0.0, 2.0, "0"), (0.5, 2.0, "0.1"), (-1.5, 10.0, "-1.5"),
                (9_007_199_254_740_991.0, 36.0, "2gosa7pa2gv"), (1e21, 16.0, "3635c9adc5dea00000"), (f64::NAN, 16.0, "NaN")] {
                assert_eq!(show(I::NumberToRadix, &[Value::num(n), Value::num(radix)]).as_deref(), Some(told));
            }
            assert_eq!(show(I::NumberToRadix, &[Value::num(1.25)]).as_deref(), Some("1.25"));
            assert_eq!(show(I::NumberToFixed, &[Value::num(1.25), Value::num(1.0)]).as_deref(), Some("1.3"));
            let list = ctx.new_list(abi::LIST, vec![Value::num(1.0), ctx.new_text("two").unwrap(), Value::NULL, Value::num(-3.0)]).unwrap();
            assert_eq!(show(I::TextJoin, &[list.clone()]).as_deref(), Some("1,two,,-3"));
            assert_eq!(show(I::TextJoin, &[list.clone(), Value::NIL]).as_deref(), Some("1,two,,-3"));
            assert_eq!(show(I::TextJoin, &[list.clone(), ctx.new_text(" and ").unwrap()]).as_deref(), Some("1 and two and  and -3"));
            assert!(ctx.method(I::TextJoin, all, &[list, Value::num(1.0)]).is_none());
        });
    }

    #[test]
    fn adding_a_symbol_raises_also_in_a_chain_of_additions() {
        with_names(rules().with(Rules::SYMBOLS_DO_NOT_CONVERT), &[], |ctx| {
            let name = ctx.new_text("x").unwrap();
            let symbol = to_symbol(ctx, &[name.clone()]).unwrap();
            for result in [
                ctx.arith(0, &name, &symbol), ctx.arith(0, &symbol, &Value::num(1.0)),
                ctx.concat(&[name, symbol.clone()]), ctx.intrinsic(I::TextAddend, vec![symbol]),
            ] {
                assert_eq!(result.err(), Some(EXCEPTION));
            }
        });
    }

    #[test]
    fn additions_join_texts_and_numbers_without_reading_a_long_text() {
        with_names(rules(), &[], |ctx| {
            let text = |s: &str| ctx.new_text(s).unwrap();
            let add = |a: &Value, b: &Value| ctx.arith(0, a, b).unwrap();
            assert_eq!(shown(ctx, &add(&text("a"), &Value::num(-0.0))), "a0");
            assert_eq!(shown(ctx, &add(&Value::num(1.5), &text("caf\u{e9} noir"))), "1.5caf\u{e9} noir");
            assert!(ctx.join_plain(&Value::num(1.0), &Value::num(2.0)).is_none());
            assert!(ctx.join_plain(&text("a"), &Value::NIL).is_none());
            let mut grown = text(&"x".repeat(300));
            for i in 0..4 {
                grown = if i % 2 == 0 { add(&grown, &text("y")) } else { add(&grown, &Value::int(i)) };
                assert_eq!(grown.with_text(|t| t.buffer.is_cons()), Some(true));
            }
            assert_eq!(ctx.text_units(&grown), 304);
            assert_eq!(shown(ctx, &grown), "x".repeat(300) + "y1y3");
            let front = ctx.concat(&[Value::int(7), text("-"), grown.clone()]).unwrap();
            assert_eq!(shown(ctx, &front), String::from("7-") + &shown(ctx, &grown));
        });
        with_names(Rules::default().with(Rules::ADD_TEXT), &[], |ctx| {
            assert!(ctx.join_plain(&ctx.new_text("a").unwrap(), &Value::int(1)).is_none());
        });
    }

    #[test]
    fn joined_numbers_keep_the_spelling_of_the_module() {
        use abi::NumberFormat::*;
        for format in [Shortest, Plain, Repr, Invariant, Significant15, Rounded14] {
            let rules = Rules::new(crate::aot_abi::ZERO_BASED, UTF16, format);
            with_names(rules, &[], |ctx| {
                for word in [
                    Word::int(i64::MIN), Word::int32(-7), Word::num(-0.0), Word::num(0.0),
                    Word::num(-13.0), Word::num(9_007_199_254_740_992.0), Word::num(9_007_199_254_740_994.0),
                    Word::num(1.25), Word::float32(-7.5), Word::num(f64::INFINITY), Word::num(f64::NAN),
                ] {
                    let mut expected = String::new();
                    push_shown(ctx, word, &mut expected);
                    let n = Value::plain(word);
                    let rendered = ctx.display_text(&n, false).unwrap();
                    assert_eq!(shown(ctx, &rendered), expected);
                    let both = ctx.concat(&[ctx.new_text("x").unwrap(), n]).unwrap();
                    assert_eq!(shown(ctx, &both), format!("x{expected}"));
                }
            });
        }
    }

    #[test]
    fn mixed_joins_keep_each_number_and_leave_a_long_end_lazy() {
        with_names(rules(), &[], |ctx| {
            let long = "z".repeat(CONS_MIN);
            let pieces = [
                ctx.new_text(&long).unwrap(), Value::num(1.25), Value::int(-9), ctx.new_text(" ").unwrap(),
                Value::num(42.0), Value::num(-0.5), Value::num(-0.0), Value::int(7),
            ];
            let joined = ctx.concat(&pieces).unwrap();
            assert_eq!(joined.with_text(|t| t.buffer.is_cons()), Some(true));
            assert_eq!(shown(ctx, &joined), format!("{long}1.25-9 42-0.507"));
            let tail = ctx.concat(&[Value::num(2.5), Value::num(7.0), pieces[0].clone()]).unwrap();
            assert_eq!(shown(ctx, &tail), format!("2.57{long}"));
            let short = ctx.concat(&[Value::int(1), ctx.new_text(".").unwrap(), Value::num(25.0)]).unwrap();
            assert_eq!(short.tag(), abi::SHORT);
            assert_eq!(shown(ctx, &short), "1.25");
        });
    }

    #[test]
    fn a_text_grows_in_its_own_buffer_only_when_nobody_else_sees_it() {
        with_names(rules(), &[], |ctx| {
            let mut cells = [ctx.new_text("a text of its own").unwrap(), Value::num(1.5), ctx.new_text("caf\u{e9} noir").unwrap()];
            // SAFETY: the cells outlive every use of the registers.
            let r = unsafe { Regs::new(cells.as_mut_ptr().cast()) };
            assert!(ctx.append_quick(&r, 0, r.word(1)));
            let buffer = r.word(0).bits;
            assert!(ctx.append_quick(&r, 0, Value::short(UTF16, b"x").unwrap().word()));
            assert_eq!(r.word(0).bits, buffer);
            assert_eq!(shown(ctx, &r.get(0)), "a text of its own1.5x");
            // Another owner keeps what it has.
            let other = r.get(0);
            assert!(!ctx.append_quick(&r, 0, r.word(2)));
            assert_eq!(shown(ctx, &other), "a text of its own1.5x");
            drop(other);
            for _ in 0..50 { assert!(ctx.append_quick(&r, 0, r.word(2))); }
            assert_eq!(shown(ctx, &r.get(0)), String::from("a text of its own1.5x") + &"caf\u{e9} noir".repeat(50));
            assert_eq!(ctx.text_units(&r.get(0)), 21 + 50 * 9);
            for word in [Word::NIL, Word::bool(true)] { assert!(!ctx.append_quick(&r, 0, word)); }
            assert!(!ctx.append_quick(&r, 1, r.word(2)));
        });
        with_names(Rules::new(crate::aot_abi::ZERO_BASED, UTF16, abi::NumberFormat::Shortest).with(Rules::ADD_TEXT), &[], |ctx| {
            let mut cells = [ctx.new_text("a text of its own").unwrap()];
            // SAFETY: as above.
            let r = unsafe { Regs::new(cells.as_mut_ptr().cast()) };
            assert!(!ctx.append_quick(&r, 0, Word::int(1)));
        });
    }

    #[test]
    fn a_dead_first_operand_can_take_a_whole_suffix_but_a_shared_one_cannot() {
        with_names(rules(), &[], |ctx| {
            let mut cells = [ctx.new_text("a long prefix ").unwrap(), Value::num(12.0),
                ctx.new_text("é").unwrap(), Value::num(-0.0), Value::int(-9)];
            // SAFETY: the cells outlive every use of the registers.
            let r = unsafe { Regs::new(cells.as_mut_ptr().cast()) };
            let join = |take: bool| ctx.concat_quick(&r, 0, 5, take.then_some(0)).unwrap().unwrap();
            r.set(0, join(true));
            let buffer = r.word(0).bits;
            let _ = ctx.hash(&r.get(0)).unwrap();
            r.set(0, join(true));
            assert_eq!(r.word(0).bits, buffer);
            let expected = ctx.new_text("a long prefix 12é0-912é0-9").unwrap();
            assert!(ctx.identical(&r.get(0), &expected));
            assert_eq!(ctx.hash(&r.get(0)).unwrap(), ctx.hash(&expected).unwrap());
            drop(join(false));
            let kept = r.get(0);
            r.set(0, join(true));
            assert!(ctx.identical(&kept, &expected));
            assert_eq!(shown(ctx, &r.get(0)), "a long prefix 12é0-912é0-912é0-9");
            r.set(2, r.get(0));
            let doubled = join(true);
            assert_eq!(shown(ctx, &doubled), format!("{0}12{0}0-9", shown(ctx, &r.get(0))));
        });
    }

    #[test]
    fn a_copy_in_the_argument_window_does_not_make_an_accumulator_shared() {
        with_names(rules(), &[], |ctx| {
            let mut cells = [ctx.new_text("a long prefix ").unwrap(), Value::NIL, Value::int(7), ctx.new_text("!").unwrap()];
            // SAFETY: all four registers are initialized and outlive the view.
            let r = unsafe { Regs::new(cells.as_mut_ptr().cast()) };
            let append = || {
                r.set(1, r.get(0));
                let joined = ctx.concat_quick(&r, 1, 3, Some(0)).unwrap().unwrap();
                r.set(0, joined);
                assert!(r.get(1).is_nil());
            };
            append();
            let address = r.word(0).bits;
            append();
            assert_eq!(r.word(0).bits, address);
            let alias = r.get(0);
            append();
            assert_eq!(shown(ctx, &alias), "a long prefix 7!7!");
            assert_eq!(shown(ctx, &r.get(0)), "a long prefix 7!7!7!");
            r.set(1, r.get(0));
            r.set(2, Value::NIL);
            assert!(ctx.concat_quick(&r, 1, 3, Some(0)).is_none());
            assert_eq!(r.word(0), r.word(1));
            r.set(2, r.get(0));
            let joined = ctx.concat_quick(&r, 1, 3, Some(2)).unwrap().unwrap();
            assert_eq!(shown(ctx, &joined), "a long prefix 7!7!7!a long prefix 7!7!7!!");
        });
    }

    #[test]
    fn a_length_failure_restores_the_dying_copy_of_the_accumulator() {
        super::super::image::tests::with_rules_budget(rules().with(Rules::IMPOSSIBLE_SIZES_THROW), 64, 2, |ctx| {
            let original = "a".repeat(ctx.text_budget() - 3);
            let mut words = [ctx.new_text(&original).unwrap(), Value::NIL, Value::int(42), ctx.new_text("!!").unwrap()];
            // SAFETY: all four registers are live throughout the join.
            let r = unsafe { Regs::new(words.as_mut_ptr().cast()) };
            r.set(1, r.get(0));
            let before = r.word(0);
            assert!(matches!(ctx.concat_quick(&r, 1, 3, Some(0)), Some(Err(EXCEPTION))));
            assert_eq!(r.word(0), before);
            assert_eq!(r.word(1), before);
            r.set(0, Value::NIL);
            assert_eq!(shown(ctx, &r.get(1)), original);
        });
    }

    #[test]
    fn appended_halves_of_a_pair_are_left_to_the_general_join() {
        with_names(rules(), &[], |ctx| {
            let pair = ctx.new_text("\u{1f642}").unwrap();
            let text = ctx.concat(&[ctx.new_text("0123456789").unwrap(), ctx.text_slice(&pair, 0, 1).unwrap()]).unwrap();
            let mut cells = [text, ctx.text_slice(&pair, 1, 2).unwrap()];
            // SAFETY: the cells outlive every use of the registers.
            let r = unsafe { Regs::new(cells.as_mut_ptr().cast()) };
            assert!(!ctx.append_quick(&r, 0, r.word(1)));
            assert!(ctx.concat_quick(&r, 0, 2, Some(0)).is_none());
        });
    }

    #[test]
    fn literal_reserved_scalars_round_trip_through_managed_text() {
        with_names(rules(), &[], |ctx| {
            let input = "ordinary \u{10f800}\u{10fc00} literal";
            let value = ctx.new_text(input).unwrap();
            let text = ctx.text_of(&value).unwrap();
            assert_eq!(outside(ctx.rules().units(), text.bytes()).as_ref(), input.as_bytes());
        });
    }

    #[test]
    fn halves_of_a_pair_become_one_character_again() {
        with_names(rules(), &[], |ctx| {
            let pair = ctx.new_text("\u{1f642}").unwrap();
            let half = |i| ctx.text_slice(&pair, i, i + 1).unwrap();
            let (high, low) = (half(0), half(1));
            for joined in [ctx.arith(0, &high, &low).unwrap(), ctx.concat(&[high.clone(), low.clone()]).unwrap(),
                ctx.intrinsic(I::TextJoin, vec![ctx.new_list(abi::LIST, vec![high.clone(), low.clone()]).unwrap(), ctx.new_text("").unwrap()]).unwrap()] {
                assert!(ctx.identical(&joined, &pair));
            }
            #[cfg(feature = "aot-regex")]
            {
                assert!(split_plain(ctx, &pair, &high, usize::MAX).is_none());
                assert!(replace_plain(ctx, &pair, &low, &pair, true).is_none());
            }
        });
    }

    #[test]
    fn trimming_takes_off_given_characters_or_only_space() {
        for (rules, both, front) in [(rules(), "- a", " a-"), (rules().with(Rules::TRIMS_SPACE_ONLY), "- a-", "- a-")] {
            with_names(rules, &[], |ctx| {
                let args = [ctx.new_text("- a-").unwrap(), ctx.new_text("-").unwrap()];
                assert_eq!(shown(ctx, &trim(ctx, &args, false, true).unwrap()), both);
                assert_eq!(shown(ctx, &trim(ctx, &args, true, false).unwrap()), front);
            });
        }
    }

    #[test]
    fn plain_calls_answer_as_the_general_functions_do() {
        with_names(rules(), &[], |ctx| {
            let text = |s: &str| ctx.new_text(s).unwrap();
            let run = |id, args: &[Value]| {
                let quick = quick_text(ctx, id, args).unwrap().unwrap();
                shown(ctx, &quick)
            };
            let on = text(" Mixed Case text ");
            assert_eq!(run(I::TextLower, &[on.clone()]), " mixed case text ");
            assert_eq!(run(I::TextUpper, &[text("abC")]), "ABC");
            assert_eq!(run(I::TextTrim, &[on.clone()]), "Mixed Case text");
            assert_eq!(run(I::TextTrimEnd, &[text("a ")]), "a");
            assert_eq!(run(I::TextSlice, &[on.clone(), Value::int(-5), Value::int(-1)]), "text");
            assert_eq!(run(I::TextBetween, &[on.clone(), Value::int(6), Value::int(1)]), "Mixed");
            assert_eq!(run(I::TextCharAt, &[on.clone(), Value::int(99)]), "");
            assert!(quick_text(ctx, I::TextAt, &[on.clone(), Value::int(99)]).unwrap().unwrap().is_nil());
            assert_eq!(quick_text(ctx, I::TextFind, &[on.clone(), text("Case")]).unwrap().unwrap().as_index(), Some(7));
            assert_eq!(quick_text(ctx, I::TextFind, &[on.clone(), text("none")]).unwrap().unwrap().as_index(), Some(-1));
            let wide = text("\u{e9}\u{1f642} end");
            assert_eq!(quick_text(ctx, I::TextFind, &[wide.clone(), text("end")]).unwrap().unwrap().as_index(), Some(4));
            // Other units than bytes, positions and values that are no texts take the general way.
            assert!(quick_text(ctx, I::TextSlice, &[wide.clone(), Value::int(1)]).is_none());
            assert!(quick_text(ctx, I::TextUpper, &[wide]).is_none());
            assert!(quick_text(ctx, I::TextStartsWith, &[on.clone(), text("M"), Value::int(1)]).is_none());
            assert!(quick_text(ctx, I::TextContains, &[on, Value::int(1)]).is_none());
        });
    }

    #[test]
    fn lists_with_numbers_and_empty_values_join() {
        with_names(rules(), &[], |ctx| {
            let text = |s: &str| ctx.new_text(s).unwrap();
            let list = ctx.new_list(abi::LIST, vec![Value::num(1.0), Value::NIL, text("b"), Value::num(2.5)]).unwrap();
            let items = with_sequence(ctx, &list, |all| join_shown(ctx, all, b"-", UTF16, true)).unwrap();
            assert_eq!(items.unwrap(), b"1--b-2.5");
            assert!(with_sequence(ctx, &list, |all| join_shown(ctx, all, b"-", UTF16, false)).unwrap().is_none());
        });
    }

    #[cfg(feature = "aot-regex")]
    #[test]
    fn texts_split_and_replace_without_a_pattern() {
        with_names(rules(), &[], |ctx| {
            let text = |s: &str| ctx.new_text(s).unwrap();
            let split = |on: &str, sep: &str, most| split_plain(ctx, &text(on), &text(sep), most).unwrap().unwrap()
                .iter().map(|v| shown(ctx, v)).collect::<Vec<_>>();
            assert_eq!(split("a,b,", ",", usize::MAX), ["a", "b", ""]);
            assert_eq!(split("a,b,c", ",", 2), ["a", "b"]);
            assert_eq!(split("", ",", usize::MAX), [""]);
            assert!(split("", "", usize::MAX).is_empty());
            assert_eq!(split("abc", "", 2), ["a", "b"]);
            let replace = |on: &str, from: &str, to: &str, every| replace_plain(ctx, &text(on), &text(from), &text(to), every)
                .map(|v| shown(ctx, &v.unwrap()));
            assert_eq!(replace("a.b.c", ".", "::", true).unwrap(), "a::b::c");
            assert_eq!(replace("a.b.c", ".", "", false).unwrap(), "ab.c");
            assert_eq!(replace("abc", "x", "y", true).unwrap(), "abc");
            assert!(replace("abc", "b", "$&", true).is_none());
            assert!(replace("abc", "", "-", true).is_none());
        });
    }
}
