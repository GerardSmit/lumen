//! The `string` library (`lstrlib.cpp`): byte semantics, Lua patterns (the matcher is
//! `lumen_common::luapat`), `format` (conversions from `lumen_common::printf`), `split`,
//! `pack` / `packsize` / `unpack`.

use crate::bind::{wrong_type, Few, Multi, OneOr, Stacked};
use crate::error::{LResult, LuauError};
use crate::memory::SMALL;
use crate::obj::{entry_of, new_entry, new_table, table};
use crate::ops;
use crate::runtime::{LuauCtx, Runtime};
use crate::saved::{Loader, Reader, Saver, Writer};
use crate::steps::{keeps, Given, Keep, Kept, Repeat, Steps, Texts};
use crate::table::Table;
use crate::value::Value;
use crate::work;
use lumen_bind::Index;
use lumen_common::float::hexfloat;
use lumen_common::limits::{InterruptHandle, TickBudget};
use lumen_common::luapat::{self, Capture, Matcher, ReplPiece, Watch};
use lumen_common::printf::{self, Spec};
use lumen_vm::string::ByteStr;

/// The longest string there can be. (Luau's own can have 1 GiB.)
pub const MAX_STRING: usize = lumen_vm::string::MAX_LEN;

/// The bytes of a short part of a string, with its place in a list of them.
const PART: usize = 64;

fn pat_err(e: luapat::PatError) -> LuauError {
    LuauError::rt(e.0)
}

/// Holds a match to the limits of the script.
struct Meter {
    ticks: Option<TickBudget>,
    interrupt: Option<InterruptHandle>,
    /// Why it was stopped.
    error: Option<LuauError>,
}

/// Steps of a match that count as one tick.
const STEPS_PER_TICK: u32 = 4;

impl Watch for Meter {
    fn go_on(&mut self, steps: u32) -> bool {
        let ticks = u64::from(steps / STEPS_PER_TICK);
        self.error = crate::runtime::hold(self.ticks.as_ref(), self.interrupt.as_ref(), ticks).err();
        self.error.is_none()
    }
}

type Metered<'a> = Matcher<'a, Meter>;

fn matcher<'a>(rt: &Runtime, src: &'a [u8], pat: &'a [u8]) -> Metered<'a> {
    Matcher::watched(src, pat, Meter { ticks: rt.tick_budget(), interrupt: rt.interrupt_handle(), error: None })
}

/// What `m` gave. The script is charged for the match so far.
fn matched<T>(rt: &mut Runtime, m: &mut Metered<'_>, r: Result<T, luapat::PatError>) -> LResult<T> {
    let found = r.map_err(|e| m.watch().error.take().unwrap_or_else(|| pat_err(e)))?;
    if m.watch().ticks.is_some() {
        let ticks = m.untold(STEPS_PER_TICK);
        if ticks != 0 {
            rt.work(u64::from(ticks))?;
        }
    }
    Ok(found)
}

fn capture_value(src: &ByteStr, c: Capture) -> Value {
    match c {
        Capture::Str(s, e) => Value::Str(src.sub(&src.as_bytes()[s..e])),
        Capture::Position(p) => Value::Num((p + 1) as f64),
    }
}

/// `init` as `find` / `match` read it: a 0-based start, or `None` past the end + 1.
fn start_of(init: Index, len: usize) -> Option<usize> {
    let i = init.resolve(len).max(0) as usize;
    (i <= len).then_some(i)
}

fn find_aux(rt: &mut Runtime, s: ByteStr, p: &[u8], init: Index, plain: bool, find: bool) -> LResult<OneOr<Stacked>> {
    let Some(start) = start_of(init, s.len()) else {
        return Ok(OneOr::One(Value::Nil));
    };
    let found = if find && (plain || luapat::no_specials(p)) {
        let found = luapat::find_plain(s.as_bytes(), p, start);
        work::search(found.as_ref().map_or(s.len(), |f| f.end) - start, p);
        found
    } else {
        let mut m = matcher(rt, s.as_bytes(), luapat::unanchored(p));
        let found = luapat::find_with(&mut m, p, start, find);
        matched(rt, &mut m, found)?
    };
    match found {
        None => Ok(OneOr::One(Value::Nil)),
        Some(f) => {
            let first = rt.tuples.len();
            if find {
                rt.tuples.push(Value::Num((f.start + 1) as f64));
                rt.tuples.push(Value::Num(f.end as f64));
            }
            rt.tuples.extend(f.captures.into_iter().map(|c| capture_value(&s, c)));
            Ok(OneOr::Other(Stacked(first)))
        }
    }
}

fn str_arg(v: &Value, argn: u32, fname: &str) -> LResult<ByteStr> {
    ops::to_str_coerce(v).ok_or_else(|| {
        LuauError::rt(format!(
            "invalid argument #{argn} to '{fname}' (string expected, got {})",
            v.type_name()
        ))
    })
}

/// The `gmatch` iterator (`gmatch_aux`): upvalues are the source, the pattern and the offset.
pub(crate) fn gmatch_step(rt: &mut Runtime, _: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    let [Some(Value::Str(ref s)), Some(Value::Str(ref p)), Some(Value::Num(pos))] = [0, 1, 2].map(|i| rt.callee_upval(i)) else {
        return Ok(());
    };
    let mut m = matcher(rt, s.as_bytes(), p.as_bytes());
    let mut src = pos as usize;
    let found = loop {
        if src > s.len() {
            break Ok(None);
        }
        m.reset();
        match m.match_at(src) {
            Ok(None) => src += 1,
            found => break found,
        }
    };
    let Some(e) = matched(rt, &mut m, found)? else {
        rt.set_callee_upval(2, Value::Num((s.len() + 1) as f64));
        return Ok(());
    };
    rt.set_callee_upval(2, Value::Num(if e == src { e + 1 } else { e } as f64));
    for c in m.each_capture(src, e, true) {
        out.push(capture_value(s, c.map_err(pat_err)?));
    }
    Ok(())
}

enum Repl {
    Str(ByteStr),
    Table(Value),
    Func(Value),
}

/// `gsub` after `count` substitutions, or in the one after that.
pub(crate) struct Gsub {
    src: ByteStr,
    anchor: bool,
    repl: Repl,
    max: i64,
    out: Vec<u8>,
    pos: usize,
    count: i64,
}

impl Gsub {
    /// Go on to the end: the text and how many substitutions were made. `pattern` is without its `^`.
    fn run(&mut self, rt: &mut Runtime, pattern: &[u8], mut given: Given) -> LResult<Few<2>> {
        let src = &self.src;
        let runs_script = match &self.repl {
            Repl::Str(_) => false,
            Repl::Table(Value::Table(t)) => table(t).meta.is_some(),
            _ => true,
        };
        let mut m = matcher(rt, src.as_bytes(), pattern);
        while self.count < self.max {
            m.reset();
            let pos = self.pos;
            let e = match m.match_at(pos) {
                Ok(e) => e,
                failed => matched(rt, &mut m, failed)?,
            };
            if let Some(e) = e {
                match &self.repl {
                    Repl::Str(r) => {
                        if let failed @ Err(_) = m.step(r.len()) {
                            matched(rt, &mut m, failed)?;
                        }
                    }
                    // What the function does counts for itself.
                    _ if runs_script => matched(rt, &mut m, Ok(()))?,
                    _ => {}
                }
                add_value(rt, &mut self.out, &m, src, &self.repl, (pos, e), &mut given)?;
                self.count += 1;
            }
            match e {
                Some(e) if e > pos => self.pos = e,
                _ if pos < src.len() => {
                    self.out.push(src[pos]);
                    self.pos += 1;
                }
                _ => break,
            }
            if self.anchor {
                break;
            }
        }
        matched(rt, &mut m, Ok(()))?;
        work::values(self.count as usize);
        self.out.extend_from_slice(&src[self.pos..]);
        Ok(Few([Value::Str(rt.text(&self.out)?), Value::Num(self.count as f64)]))
    }
}

keeps! { Gsub { src, anchor, repl, max, out, pos, count } }

impl Keep for Repl {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        match self {
            Repl::Str(text) => text.kept(kept),
            Repl::Table(v) | Repl::Func(v) => v.kept(kept),
        }
    }

    fn save(&self, to: &mut Saver<'_>, w: &mut Writer) -> Result<(), String> {
        match self {
            Repl::Str(text) => to.value(w, &Value::Str(text.clone())),
            Repl::Table(v) | Repl::Func(v) => to.value(w, v),
        }
        Ok(())
    }

    fn load(from: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<Self, String> {
        Ok(match from.value(r)? {
            Value::Str(text) => Repl::Str(text),
            v @ Value::Table(_) => Repl::Table(v),
            v => Repl::Func(v),
        })
    }
}

impl Steps for (Gsub, Vec<u8>) {
    const NAME: &'static str = "gsub";

    fn go(&mut self, rt: &mut Runtime, given: Given) -> LResult<Vec<Value>> {
        self.0.run(rt, &self.1, given).map(|r| r.0.into())
    }
}

/// One substitution of `gsub` (`add_value`), for the match `s..e`.
fn add_value(
    rt: &mut Runtime,
    out: &mut Vec<u8>,
    m: &Metered<'_>,
    src: &ByteStr,
    repl: &Repl,
    (s, e): (usize, usize),
    given: &mut Given,
) -> LResult<()> {
    let v = match repl {
        Repl::Str(r) => {
            let mut added = Ok(());
            luapat::expand_repl(m, r.as_bytes(), s, e, |piece| {
                if added.is_err() {
                    return;
                }
                added = match piece {
                    ReplPiece::Lit(b) => rt.append(out, b),
                    ReplPiece::Capture(Capture::Str(a, b)) => rt.append(out, &src[a..b]),
                    ReplPiece::Capture(Capture::Position(p)) => {
                        rt.append(out, crate::number::num_to_string((p + 1) as f64).as_bytes())
                    }
                };
            })
            .map_err(pat_err)?;
            return added;
        }
        Repl::Table(t) => {
            let k = capture_value(src, m.capture(0, s, e).map_err(pat_err)?);
            let _working = rt.working(out.capacity());
            rt.step(given, |rt| ops::index(rt, t, &k))?
        }
        Repl::Func(f) => {
            let args: Vec<Value> = m
                .each_capture(s, e, true)
                .map(|c| c.map(|c| capture_value(src, c)).map_err(pat_err))
                .collect::<LResult<_>>()?;
            let _working = rt.working(out.capacity());
            rt.step(given, |rt| rt.call_first(f, &args))?
        }
    };
    match v {
        Value::Nil | Value::Bool(false) => out.extend_from_slice(&src[s..e]),
        Value::Str(r) => rt.append(out, &r)?,
        Value::Num(n) => {
            out.extend_from_slice(crate::number::num_to_text(n, crate::number::style(rt.lua)).as_bytes())
        }
        o => {
            return Err(LuauError::rt(format!(
                "invalid replacement value (a {})",
                o.type_name()
            )))
        }
    }
    Ok(())
}

fn add_quoted(out: &mut Vec<u8>, s: &[u8]) {
    out.push(b'"');
    for &c in s {
        match c {
            b'"' | b'\\' | b'\n' => {
                out.push(b'\\');
                out.push(c);
            }
            b'\r' => out.extend_from_slice(b"\\r"),
            0 => out.extend_from_slice(b"\\000"),
            c => out.push(c),
        }
    }
    out.push(b'"');
}

/// `%q` as Lua 5.2 writes it: control characters are decimal escapes, of three digits when a
/// digit follows.
fn add_quoted_lua(out: &mut Vec<u8>, s: &[u8]) {
    out.push(b'"');
    for (i, &c) in s.iter().enumerate() {
        match c {
            b'"' | b'\\' | b'\n' => out.extend_from_slice(&[b'\\', c]),
            c if c.is_ascii_control() => {
                let digit_next = s.get(i + 1).is_some_and(u8::is_ascii_digit);
                let escape = if digit_next { format!("\\{c:03}") } else { format!("\\{c}") };
                out.extend_from_slice(escape.as_bytes());
            }
            c => out.push(c),
        }
    }
    out.push(b'"');
}

/// `%c` and `%s` of `body`, padded to the width: with zeros under the `0` flag, as the C
/// libraries of the reference implementations do.
fn pad_text(spec: &Spec, body: &[u8]) -> Vec<u8> {
    let mut out = printf::format_bytes(spec, body);
    if spec.zero && !spec.minus {
        let taken = spec.precision.map_or(body.len(), |p| p.min(body.len()));
        let padding = out.len() - taken;
        out[..padding].fill(b'0');
    }
    out
}

/// `string.format` (`str_format`).
pub fn format(rt: &mut Runtime, fmt: &[u8], args: &[Value]) -> LResult<ByteStr> {
    format_with(rt, fmt, args, false)
}

/// A number with more digits than this takes as long as so many calls.
const MANY_DIGITS: usize = 40;

/// [`format`], or with `lua` what Lua adds to it: `%s` of any value, `%a`, and `%q` of numbers,
/// booleans and nil.
pub(crate) fn format_with(rt: &mut Runtime, fmt: &[u8], args: &[Value], lua: bool) -> LResult<ByteStr> {
    let mut texts = Texts::default();
    let r = formatted(rt, fmt, args, lua, &mut texts);
    rt.keep(r, || {
        texts.again::<Formatted>((fmt.to_vec(), args.to_vec(), lua))
    })
}

/// The end of a `format`: the format and its values, and whether it is Lua's.
pub(crate) struct Formatted;

impl Repeat for Formatted {
    const NAME: &'static str = "format";
    type Kept = (Vec<u8>, Vec<Value>, bool);

    fn run(rt: &mut Runtime, (fmt, args, lua): &Self::Kept, texts: &mut Texts) -> LResult<Vec<Value>> {
        Ok(vec![Value::Str(formatted(rt, fmt, args, *lua, texts)?)])
    }
}

#[inline(always)]
fn formatted(rt: &mut Runtime, fmt: &[u8], args: &[Value], lua: bool, texts: &mut Texts) -> LResult<ByteStr> {
    work::letters(fmt.len());
    let mut out = Vec::with_capacity(fmt.len() + 16);
    let mut arg = 0usize;
    let mut i = 0;
    let missing = |arg: usize| LuauError::rt(format!("missing argument #{}", arg + 1));
    let strict = rt.lua;
    let num = |v: &Value, arg: usize| -> LResult<f64> {
        ops::to_number_in(v, strict).ok_or_else(|| {
            LuauError::rt(format!(
                "invalid argument #{} to 'format' (number expected, got {})",
                arg + 1,
                v.type_name()
            ))
        })
    };
    while i < fmt.len() {
        let c = fmt[i];
        i += 1;
        if c != b'%' {
            out.push(c);
            continue;
        }
        if fmt.get(i) == Some(&b'%') {
            out.push(b'%');
            i += 1;
            continue;
        }
        if fmt.get(i) == Some(&b'*') {
            i += 1;
            arg += 1;
            let v = args.get(arg - 1).ok_or_else(|| missing(arg))?;
            let s = texts.of(rt, arg, v, out.capacity())?;
            rt.append(&mut out, &s)?;
            continue;
        }
        arg += 1;
        let v = args.get(arg - 1).ok_or_else(|| missing(arg))?;
        let (spec, used) = Spec::parse(&fmt[i..], 2).map_err(LuauError::rt)?;
        let has_form = used > 0;
        i += used;
        let conv = fmt.get(i).copied().unwrap_or(0);
        i += 1;
        match conv {
            b'c' => {
                // A precision does not shorten a character.
                let spec = Spec { precision: None, ..spec };
                out.extend(pad_text(&spec, &[num(v, arg)? as i64 as u8]));
            }
            b'd' | b'i' => printf::push_signed(&mut out, &spec, num(v, arg)? as i64),
            b'o' | b'u' | b'x' | b'X' => {
                let d = num(v, arg)?;
                let u = if d < 0.0 { d as i64 as u64 } else { d as u64 };
                out.extend(printf::format_unsigned(&spec, u, conv));
            }
            b'e' | b'E' | b'f' | b'g' | b'G' => {
                let digits = printf::format_float(&spec, num(v, arg)?, conv);
                if digits.len() > MANY_DIGITS {
                    work::calls(digits.len());
                }
                out.extend(digits);
            }
            b'a' | b'A' if lua => out.extend(hexfloat::printf(&spec, num(v, arg)?, conv == b'A')),
            b'q' => match v {
                Value::Nil | Value::Bool(_) if lua => out.extend_from_slice(&ops::tostring(rt, v)?),
                _ => {
                    let s = match v {
                        Value::Num(_) if lua => ops::tostring(rt, v)?,
                        _ => str_arg(v, arg as u32 + 1, "format")?,
                    };
                    work::calls(4 + s.len() / 8);
                    let mut quoted = Vec::new();
                    if lua {
                        add_quoted_lua(&mut quoted, &s);
                    } else {
                        add_quoted(&mut quoted, &s);
                    }
                    rt.append(&mut out, &quoted)?;
                }
            },
            b's' => {
                let s = if lua { texts.of(rt, arg, v, out.capacity())? } else { str_arg(v, arg as u32 + 1, "format")? };
                if !has_form || (spec.precision.is_none() && s.len() >= 100) {
                    rt.append(&mut out, &s)?;
                } else {
                    // C's `%s` stops at a NUL.
                    let end = s.iter().position(|&b| b == 0).unwrap_or(s.len());
                    work::bytes(end);
                    out.extend(pad_text(&spec, &s[..end]));
                }
            }
            b'*' => return Err(LuauError::rt("'%*' does not take a form")),
            c => {
                return Err(LuauError::rt(format!(
                    "invalid option '%{}' to 'format'",
                    c as char
                )))
            }
        }
    }
    rt.text(&out)
}

/// Where `sep`, which is not empty, is in `s`, from the left and without overlaps.
fn places_of<'a>(s: &'a [u8], sep: &'a [u8]) -> impl Iterator<Item = usize> + 'a {
    let mut from = 0;
    std::iter::from_fn(move || {
        let at = lumen_common::search::find_from(s, sep, from)?;
        from = at + sep.len();
        Some(at)
    })
}

/// `s` written `n` times with `sep` between.
pub(crate) fn repeated(rt: &mut LuauCtx, s: &[u8], n: i32, sep: &[u8]) -> LResult<ByteStr> {
    let unit = s.len() + sep.len();
    if n <= 0 || unit == 0 {
        return Ok(ByteStr::from(""));
    }
    let n = n as usize;
    if unit > MAX_STRING / n {
        return Err(LuauError::rt("resulting string too large"));
    }
    rt.room_for_text(unit * n)?;
    work::bytes(unit * n);
    let all = if sep.is_empty() { s.repeat(n) } else { [s, sep].concat().repeat(n) };
    rt.text(&all[..all.len() - sep.len()])
}

#[lumen_bind::module(name = "string")]
pub mod string {
    use super::*;

    #[op(coerce)]
    pub fn len(s: &[u8]) -> f64 {
        s.len() as f64
    }

    #[op(coerce, leaf)]
    pub fn sub(rt: &mut LuauCtx, s: ByteStrArg, i: Index, #[default(Index(-1))] j: Index) -> ByteStr {
        let s = s.0;
        let n = s.len();
        let start = i.resolve(n).max(0) as usize;
        let end = (j.resolve(n) + 1).clamp(0, n as i64) as usize;
        let piece = if start < end { &s.as_bytes()[start..end] } else { &[] };
        rt.texts.short(piece).unwrap_or_else(|| s.sub(piece))
    }

    #[op(coerce)]
    pub fn upper(s: &[u8]) -> ByteStr {
        work::bytes(s.len());
        ByteStr::from(s.to_ascii_uppercase())
    }

    #[op(coerce)]
    pub fn lower(s: &[u8]) -> ByteStr {
        work::bytes(s.len());
        ByteStr::from(s.to_ascii_lowercase())
    }

    #[op(coerce)]
    pub fn reverse(s: &[u8]) -> ByteStr {
        work::bytes(s.len());
        let mut v = s.to_vec();
        v.reverse();
        ByteStr::from(v)
    }

    #[op(coerce, leaf)]
    pub fn rep(rt: &mut LuauCtx, s: ByteStrArg, n: i32) -> LResult<ByteStr> {
        repeated(rt, &s.0, n, b"")
    }

    #[op(coerce, leaf)]
    pub fn byte(rt: &mut LuauCtx, s: &[u8], #[default(Index(0))] i: Index, j: Option<Index>) -> LResult<OneOr<Stacked>> {
        let n = s.len();
        let start = i.resolve(n).max(0) as usize;
        let end = (j.unwrap_or(i).resolve(n) + 1).clamp(0, n as i64) as usize;
        Ok(match s.get(start..end).unwrap_or_default() {
            [b] => OneOr::One(Value::Num(f64::from(*b))),
            bytes => {
                if bytes.len() >= SMALL {
                    // On the way they are in a list and on the stack.
                    rt.make_room(bytes.len() * 2 * size_of::<Value>())?;
                }
                work::values(bytes.len());
                let first = rt.tuples.len();
                rt.tuples.extend(bytes.iter().map(|&b| Value::Num(f64::from(b))));
                OneOr::Other(Stacked(first))
            }
        })
    }

    #[op(coerce, leaf)]
    pub fn char(rt: &mut LuauCtx, #[varargs] codes: &[Value]) -> LResult<ByteStr> {
        work::values(codes.len());
        let strict = rt.lua;
        let code = |k: usize, v: &Value| {
            let c = ops::to_number_in(v, strict).ok_or_else(|| {
                LuauError::rt(format!(
                    "invalid argument #{} to 'char' (number expected, got {})",
                    k + 1,
                    v.type_name()
                ))
            })?;
            let c = c as i32;
            if !(0..=255).contains(&c) {
                return Err(LuauError::rt(format!(
                    "invalid argument #{} to 'char' (invalid value)",
                    k + 1
                )));
            }
            Ok(c as u8)
        };
        let short = match codes {
            [] => rt.texts.short(&[]),
            [v] => rt.texts.short(&[code(0, v)?]),
            _ => None,
        };
        match short {
            Some(s) => Ok(s),
            None => {
                let bytes: LResult<Vec<u8>> = codes.iter().enumerate().map(|(k, v)| code(k, v)).collect();
                Ok(ByteStr::from(bytes?))
            }
        }
    }

    #[op(coerce, leaf)]
    pub fn find(rt: &mut LuauCtx, s: ByteStrArg, p: &[u8], #[default(Index(0))] init: Index, plain: bool) -> LResult<OneOr<Stacked>> {
        find_aux(rt, s.0, p, init, plain, true)
    }

    #[op(coerce, leaf, name = "match")]
    pub fn match_(rt: &mut LuauCtx, s: ByteStrArg, p: &[u8], #[default(Index(0))] init: Index) -> LResult<OneOr<Stacked>> {
        find_aux(rt, s.0, p, init, false, false)
    }

    #[op(coerce)]
    pub fn gmatch(s: ByteStrArg, p: ByteStrArg) -> Value {
        new_entry(
            "gmatch",
            entry_of!(gmatch_step),
            vec![Value::Str(s.0), Value::Str(p.0), Value::Num(0.0)],
        )
    }

    #[op(coerce, leaf, hint(luau(steps)))]
    pub fn gsub(rt: &mut LuauCtx, s: ByteStrArg, p: &[u8], repl: &Value, n: Option<i32>) -> LResult<Few<2>> {
        let src = s.0;
        let repl = match repl {
            Value::Str(_) | Value::Num(_) => {
                let text = ops::to_text(repl, crate::number::style(rt.lua));
                Repl::Str(text.unwrap_or_else(|| ByteStr::from("")))
            }
            Value::Table(t) => {
                if table(t).meta.is_some() {
                    rt.runs_script()?;
                }
                Repl::Table(repl.clone())
            }
            Value::Function(_) => {
                rt.runs_script()?;
                Repl::Func(repl.clone())
            }
            o => return Err(wrong_type(o, 3, Some("gsub"), "string/function/table", o.type_name())),
        };
        // Lua reads the maximum as an unsigned number, so a negative one is no limit.
        let max = n.filter(|&n| n >= 0 || !rt.lua).map_or(src.len() as i64 + 1, i64::from);
        if let Repl::Str(r) = &repl {
            if !p.is_empty() && luapat::is_literal(p) && !r.as_bytes().contains(&b'%') {
                let mut out = Vec::with_capacity(src.len());
                let (mut pos, mut count) = (0usize, 0i64);
                while count < max {
                    let Some(found) = luapat::find_plain(&src, p, pos) else { break };
                    rt.append(&mut out, &src[pos..found.start])?;
                    rt.append(&mut out, r.as_bytes())?;
                    pos = found.end;
                    count += 1;
                }
                work::search(src.len(), p);
                work::letters(count as usize);
                rt.append(&mut out, &src[pos..])?;
                return Ok(Few([Value::Str(rt.text(&out)?), Value::Num(count as f64)]));
            }
        }
        let pattern = luapat::unanchored(p);
        let mut gsub = Gsub {
            anchor: p.first() == Some(&b'^'),
            out: Vec::with_capacity(src.len()),
            src,
            repl,
            max,
            pos: 0,
            count: 0,
        };
        let r = gsub.run(rt, pattern, None);
        rt.keep(r, || (gsub, pattern.to_vec()))
    }

    #[op(coerce, leaf, hint(luau(steps)))]
    pub fn format(rt: &mut LuauCtx, fmt: &[u8], #[varargs] args: &[Value]) -> LResult<ByteStr> {
        super::format(rt, fmt, args)
    }

    #[op(coerce, leaf)]
    pub fn split(rt: &mut LuauCtx, s: ByteStrArg, sep: Option<ByteStrArg>) -> LResult<Value> {
        let s = s.0;
        let sep = sep.map_or_else(|| ByteStr::from(","), |a| a.0);
        work::search(s.len(), &sep);
        if s.len() >= SMALL {
            let parts = if sep.is_empty() { s.len() } else { 1 + places_of(&s, &sep).count() };
            rt.make_room(parts * PART)?;
        }
        let mut parts = Vec::new();
        if sep.is_empty() {
            for i in 0..s.len() {
                parts.push(Value::Str(s.sub(&s.as_bytes()[i..i + 1])));
            }
            work::values(parts.len());
            return Ok(new_table(Table::from_array(parts)));
        }
        let mut start = 0;
        for at in places_of(&s, &sep) {
            parts.push(Value::Str(s.sub(&s.as_bytes()[start..at])));
            start = at + sep.len();
        }
        parts.push(Value::Str(s.sub(&s.as_bytes()[start..])));
        work::values(parts.len());
        Ok(new_table(Table::from_array(parts)))
    }

    #[op(coerce, leaf)]
    pub fn pack(rt: &mut LuauCtx, fmt: &[u8], #[varargs] args: &[Value]) -> LResult<ByteStr> {
        work::values(fmt.len());
        let packed = crate::stdlib::pack::pack(fmt, args, rt.longest_text())?;
        work::bytes(packed.len());
        rt.text(&packed)
    }

    #[op(coerce)]
    pub fn packsize(fmt: &[u8]) -> LResult<f64> {
        work::letters(fmt.len());
        crate::stdlib::pack::packsize(fmt)
    }

    #[op(coerce, leaf)]
    pub fn unpack(rt: &mut LuauCtx, fmt: &[u8], data: &[u8], #[default(Index(0))] pos: Index) -> LResult<Multi> {
        if fmt.len() >= SMALL {
            rt.make_room(fmt.len() * 2 * size_of::<Value>())?;
        }
        work::values(fmt.len());
        crate::stdlib::pack::unpack(fmt, data, pos).map(Multi)
    }
}

/// A string argument kept as a Luau string (no copy; numbers are converted).
pub struct ByteStrArg(pub ByteStr);

impl<'a> lumen_bind::FromArg<'a, crate::bind::Luau> for ByteStrArg {
    fn from_arg(cx: &'a crate::bind::Cx<'_>, v: &'a Value, at: lumen_bind::Slot) -> LResult<Self> {
        match v {
            Value::Str(s) => Ok(ByteStrArg(s.clone())),
            Value::Num(n) => {
                let lua = <crate::bind::Luau as lumen_bind::Host>::with_ctx(cx, |rt| rt.lua);
                Ok(ByteStrArg(ByteStr::from(crate::number::num_to_text(*n, crate::number::style(lua)))))
            }
            _ => Err(cx.type_error(v, at, "string")),
        }
    }
}

/// Install the string library and the string metatable (`("x"):upper()`).
pub fn open(rt: &mut Runtime) -> LResult<()> {
    let lib = crate::bind::install_module::<string::Module>(rt, Some("string"))?;
    let mut mt = Table::new();
    mt.set_str("__index", lib);
    if let Value::Table(g) = new_table(mt) {
        rt.type_meta[4] = Some(g);
    }
    Ok(())
}
