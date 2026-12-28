//! The `string` library (`lstrlib.cpp`): byte semantics, Lua patterns (the matcher is
//! `lumen_common::luapat`), `format` (conversions from `lumen_common::printf`), `split`,
//! `pack` / `packsize` / `unpack`.

use crate::bind::{Multi, OneOr};
use crate::error::{LResult, LuauError};
use crate::memory::SMALL;
use crate::obj::{new_native, new_table};
use crate::ops;
use crate::runtime::{LuauCtx, Runtime};
use crate::table::Table;
use crate::value::Value;
use lumen_bind::Index;
use lumen_common::float::hexfloat;
use lumen_common::luapat::{self, Capture, Matcher, ReplPiece};
use lumen_common::printf::{self, Spec};
use lumen_vm::string::ByteStr;

/// The longest string there can be. (Luau's own can have 1 GiB.)
pub const MAX_STRING: usize = lumen_vm::string::MAX_LEN;

/// The bytes of a short part of a string, with its place in a list of them.
const PART: usize = 64;

fn pat_err(e: luapat::PatError) -> LuauError {
    LuauError::rt(e.0)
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

fn find_aux(s: ByteStr, p: &[u8], init: Index, plain: bool, find: bool) -> LResult<Multi> {
    let Some(start) = start_of(init, s.len()) else {
        return Ok(Multi(vec![Value::Nil]));
    };
    match luapat::find(s.as_bytes(), p, start, plain, find).map_err(pat_err)? {
        None => Ok(Multi(vec![Value::Nil])),
        Some(f) => {
            let mut out = Vec::new();
            if find {
                out.push(Value::Num((f.start + 1) as f64));
                out.push(Value::Num(f.end as f64));
            }
            out.extend(f.captures.into_iter().map(|c| capture_value(&s, c)));
            Ok(Multi(out))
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
fn gmatch_step(rt: &mut Runtime, _: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    let up = rt.callee_upvals();
    let (Some(Value::Str(s)), Some(Value::Str(p)), Some(Value::Num(pos))) = (up.first(), up.get(1), up.get(2))
    else {
        return Ok(());
    };
    let mut m = Matcher::new(s.as_bytes(), p.as_bytes());
    let mut src = *pos as usize;
    while src <= s.len() {
        m.reset();
        if let Some(e) = m.match_at(src).map_err(pat_err)? {
            let next = if e == src { e + 1 } else { e };
            rt.set_callee_upval(2, Value::Num(next as f64));
            for c in m.captures(src, e, true).map_err(pat_err)? {
                out.push(capture_value(s, c));
            }
            return Ok(());
        }
        src += 1;
    }
    rt.set_callee_upval(2, Value::Num((s.len() + 1) as f64));
    Ok(())
}

enum Repl {
    Str(ByteStr),
    Table(Value),
    Func(Value),
}

/// One substitution of `gsub` (`add_value`).
fn add_value(
    rt: &mut Runtime,
    out: &mut Vec<u8>,
    m: &Matcher<'_>,
    src: &ByteStr,
    repl: &Repl,
    s: usize,
    e: usize,
) -> LResult<()> {
    let v = match repl {
        Repl::Str(r) => {
            for piece in luapat::expand_repl(m, r.as_bytes(), s, e).map_err(pat_err)? {
                match piece {
                    ReplPiece::Lit(b) => rt.append(out, b)?,
                    ReplPiece::Capture(Capture::Str(a, b)) => rt.append(out, &src[a..b])?,
                    ReplPiece::Capture(Capture::Position(p)) => {
                        out.extend_from_slice(crate::number::num_to_string((p + 1) as f64).as_bytes())
                    }
                }
            }
            return Ok(());
        }
        Repl::Table(t) => {
            let k = capture_value(src, m.capture(0, s, e).map_err(pat_err)?);
            ops::index(rt, t, &k)?
        }
        Repl::Func(f) => {
            let args: Vec<Value> = m
                .captures(s, e, true)
                .map_err(pat_err)?
                .into_iter()
                .map(|c| capture_value(src, c))
                .collect();
            rt.call(f, &args)?.into_iter().next().unwrap_or(Value::Nil)
        }
    };
    match v {
        Value::Nil | Value::Bool(false) => out.extend_from_slice(&src[s..e]),
        Value::Str(r) => rt.append(out, &r)?,
        Value::Num(n) => out.extend_from_slice(crate::number::num_to_string(n).as_bytes()),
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

/// C's `%a`: the shortest hexadecimal form of `x`.
fn hex_float(x: f64) -> String {
    let mut s = hexfloat::format(x);
    if let (Some(_), Some(p)) = (s.find('.'), s.find('p')) {
        let end = s[..p].trim_end_matches('0').trim_end_matches('.').len();
        s.replace_range(end..p, "");
    }
    s
}

/// A number as `%q` writes it in Lua: a literal that reads back as the same value.
fn add_quoted_number(out: &mut Vec<u8>, n: f64) {
    let text = if n.is_nan() {
        "(0/0)".to_string()
    } else if n.is_infinite() {
        if n > 0.0 { "1e9999" } else { "-1e9999" }.to_string()
    } else if n.fract() == 0.0 && n.abs() < 9.0e18 {
        crate::number::num_to_string(n)
    } else {
        hex_float(n)
    };
    out.extend_from_slice(text.as_bytes());
}

/// `string.format` (`str_format`).
pub fn format(rt: &mut Runtime, fmt: &[u8], args: &[Value]) -> LResult<ByteStr> {
    format_with(rt, fmt, args, false)
}

/// [`format`], or with `lua` what Lua adds to it: `%s` of any value, `%a`, and `%q` of numbers,
/// booleans and nil.
pub(crate) fn format_with(rt: &mut Runtime, fmt: &[u8], args: &[Value], lua: bool) -> LResult<ByteStr> {
    let mut out = Vec::with_capacity(fmt.len() + 16);
    let mut arg = 0usize;
    let mut i = 0;
    let missing = |arg: usize| LuauError::rt(format!("missing argument #{}", arg + 1));
    let num = |v: &Value, arg: usize| -> LResult<f64> {
        ops::to_number(v).ok_or_else(|| {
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
            let s = ops::tostring(rt, v)?;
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
            b'c' => out.extend(printf::format_char(&spec, num(v, arg)? as i64 as u8)),
            b'd' | b'i' => out.extend(printf::format_signed(&spec, num(v, arg)? as i64)),
            b'o' | b'u' | b'x' | b'X' => {
                let d = num(v, arg)?;
                let u = if d < 0.0 { d as i64 as u64 } else { d as u64 };
                out.extend(printf::format_unsigned(&spec, u, conv));
            }
            b'e' | b'E' | b'f' | b'g' | b'G' => out.extend(printf::format_float(&spec, num(v, arg)?, conv)),
            b'a' | b'A' if lua => {
                if spec.precision.is_some() {
                    return Err(LuauError::rt("'%a' with a precision is not supported"));
                }
                let n = num(v, arg)?;
                let mut s = hex_float(n);
                if spec.plus && !s.starts_with('-') {
                    s.insert(0, '+');
                }
                if conv == b'A' {
                    s.make_ascii_uppercase();
                }
                out.extend(printf::format_bytes(&spec, s.as_bytes()));
            }
            b'q' => match v {
                Value::Num(n) if lua => add_quoted_number(&mut out, *n),
                Value::Nil | Value::Bool(_) if lua => out.extend_from_slice(&ops::tostring(rt, v)?),
                _ => {
                    let s = str_arg(v, arg as u32 + 1, "format")?;
                    let mut quoted = Vec::new();
                    add_quoted(&mut quoted, &s);
                    rt.append(&mut out, &quoted)?;
                }
            },
            b's' => {
                let s = if lua { ops::tostring(rt, v)? } else { str_arg(v, arg as u32 + 1, "format")? };
                if !has_form || (spec.precision.is_none() && s.len() >= 100) {
                    rt.append(&mut out, &s)?;
                } else {
                    // C's `%s` stops at a NUL.
                    let end = s.iter().position(|&b| b == 0).unwrap_or(s.len());
                    out.extend(printf::format_bytes(&spec, &s[..end]));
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

/// How often `sep`, which is not empty, is in `s`, from the left and without overlaps.
fn count_of(s: &[u8], sep: &[u8]) -> usize {
    let (mut i, mut n) = (0, 0);
    while i + sep.len() <= s.len() {
        if s[i..].starts_with(sep) {
            n += 1;
            i += sep.len();
        } else {
            i += 1;
        }
    }
    n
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
        ByteStr::from(s.to_ascii_uppercase())
    }

    #[op(coerce)]
    pub fn lower(s: &[u8]) -> ByteStr {
        ByteStr::from(s.to_ascii_lowercase())
    }

    #[op(coerce)]
    pub fn reverse(s: &[u8]) -> ByteStr {
        let mut v = s.to_vec();
        v.reverse();
        ByteStr::from(v)
    }

    #[op(coerce, leaf)]
    pub fn rep(rt: &mut LuauCtx, s: &[u8], n: i32) -> LResult<ByteStr> {
        repeated(rt, s, n, b"")
    }

    #[op(coerce, leaf)]
    pub fn byte(rt: &mut LuauCtx, s: &[u8], #[default(Index(0))] i: Index, j: Option<Index>) -> LResult<OneOr<Multi>> {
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
                OneOr::Other(Multi(bytes.iter().map(|&b| Value::Num(f64::from(b))).collect()))
            }
        })
    }

    #[op(coerce, leaf)]
    pub fn char(rt: &mut LuauCtx, #[varargs] codes: &[Value]) -> LResult<ByteStr> {
        let code = |k: usize, v: &Value| {
            let c = ops::to_number(v).ok_or_else(|| {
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

    #[op(coerce)]
    pub fn find(s: ByteStrArg, p: &[u8], #[default(Index(0))] init: Index, plain: bool) -> LResult<Multi> {
        find_aux(s.0, p, init, plain, true)
    }

    #[op(coerce, name = "match")]
    pub fn match_(s: ByteStrArg, p: &[u8], #[default(Index(0))] init: Index) -> LResult<Multi> {
        find_aux(s.0, p, init, false, false)
    }

    #[op(coerce)]
    pub fn gmatch(s: ByteStrArg, p: ByteStrArg) -> Value {
        new_native(
            "gmatch",
            gmatch_step,
            vec![Value::Str(s.0), Value::Str(p.0), Value::Num(0.0)],
        )
    }

    #[op(coerce)]
    pub fn gsub(rt: &mut LuauCtx, s: ByteStrArg, p: &[u8], repl: Value, n: Option<i32>) -> LResult<Multi> {
        let src = s.0;
        let repl = match &repl {
            Value::Str(_) | Value::Num(_) => Repl::Str(ops::to_str_coerce(&repl).unwrap_or_else(|| ByteStr::from(""))),
            Value::Table(_) => Repl::Table(repl.clone()),
            Value::Function(_) => Repl::Func(repl.clone()),
            o => {
                return Err(LuauError::rt(format!(
                    "invalid argument #3 to 'gsub' (string/function/table expected, got {})",
                    o.type_name()
                )))
            }
        };
        let max = n.map_or(src.len() as i64 + 1, |n| n as i64);
        let anchor = p.first() == Some(&b'^');
        let pat = if anchor { &p[1..] } else { p };
        let mut m = Matcher::new(src.as_bytes(), pat);
        let mut out = Vec::with_capacity(src.len());
        let mut pos = 0usize;
        let mut count = 0i64;
        while count < max {
            m.reset();
            let e = m.match_at(pos).map_err(pat_err)?;
            if let Some(e) = e {
                count += 1;
                add_value(rt, &mut out, &m, &src, &repl, pos, e)?;
            }
            match e {
                Some(e) if e > pos => pos = e,
                _ if pos < src.len() => {
                    out.push(src[pos]);
                    pos += 1;
                }
                _ => break,
            }
            if anchor {
                break;
            }
        }
        out.extend_from_slice(&src[pos..]);
        Ok(Multi(vec![Value::Str(rt.text(&out)?), Value::Num(count as f64)]))
    }

    #[op(coerce)]
    pub fn format(rt: &mut LuauCtx, fmt: &[u8], #[varargs] args: &[Value]) -> LResult<ByteStr> {
        super::format(rt, fmt, args)
    }

    #[op(coerce, leaf)]
    pub fn split(rt: &mut LuauCtx, s: ByteStrArg, sep: Option<ByteStrArg>) -> LResult<Value> {
        let s = s.0;
        let sep = sep.map_or_else(|| ByteStr::from(","), |a| a.0);
        if s.len() >= SMALL {
            let parts = if sep.is_empty() { s.len() } else { 1 + count_of(&s, &sep) };
            rt.make_room(parts * PART)?;
        }
        let mut parts = Vec::new();
        if sep.is_empty() {
            for i in 0..s.len() {
                parts.push(Value::Str(s.sub(&s.as_bytes()[i..i + 1])));
            }
            return Ok(new_table(Table::from_array(parts)));
        }
        let mut start = 0;
        let mut i = 0;
        while i + sep.len() <= s.len() {
            if s[i..i + sep.len()] == sep[..] {
                parts.push(Value::Str(s.sub(&s.as_bytes()[start..i])));
                i += sep.len();
                start = i;
            } else {
                i += 1;
            }
        }
        parts.push(Value::Str(s.sub(&s.as_bytes()[start..])));
        Ok(new_table(Table::from_array(parts)))
    }

    #[op(coerce, leaf)]
    pub fn pack(rt: &mut LuauCtx, fmt: &[u8], #[varargs] args: &[Value]) -> LResult<ByteStr> {
        let packed = crate::stdlib::pack::pack(fmt, args, rt.longest_text())?;
        rt.text(&packed)
    }

    #[op(coerce)]
    pub fn packsize(fmt: &[u8]) -> LResult<f64> {
        crate::stdlib::pack::packsize(fmt)
    }

    #[op(coerce, leaf)]
    pub fn unpack(rt: &mut LuauCtx, fmt: &[u8], data: &[u8], #[default(Index(0))] pos: Index) -> LResult<Multi> {
        if fmt.len() >= SMALL {
            rt.make_room(fmt.len() * 2 * size_of::<Value>())?;
        }
        crate::stdlib::pack::unpack(fmt, data, pos).map(Multi)
    }
}

/// A string argument kept as a Luau string (no copy; numbers are converted).
pub struct ByteStrArg(pub ByteStr);

impl<'a> lumen_bind::FromArg<'a, crate::bind::Luau> for ByteStrArg {
    fn from_arg(cx: &'a crate::bind::Cx<'_>, v: &'a Value, at: lumen_bind::Slot) -> LResult<Self> {
        ops::to_str_coerce(v)
            .map(ByteStrArg)
            .ok_or_else(|| cx.type_error(v, at, "string"))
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
