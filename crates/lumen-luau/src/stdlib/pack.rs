//! `string.pack` / `packsize` / `unpack` (Lua 5.3's format language as Luau has it: `j`, `J`,
//! `T` are 4 bytes, `l` / `L` 8, numbers are doubles).

use crate::error::{LResult, LuauError};
use crate::ops;
use crate::value::Value;
use lumen_bind::Index;

const MAX_INT_SIZE: usize = 16;
const SZINT: usize = 8;
const MAX_ALIGN: usize = 8;
const MAX_SIZE: usize = super::string::MAX_STRING;

#[derive(Clone, Copy, PartialEq, Eq)]
enum K {
    Int,
    Uint,
    Float,
    Char,
    Str,
    Zstr,
    Padding,
    PadAlign,
    Nop,
}

struct Header {
    little: bool,
    max_align: usize,
}

fn err(msg: impl AsRef<str>) -> LuauError {
    LuauError::rt(msg.as_ref())
}

fn arg_err(fname: &str, n: usize, msg: &str) -> LuauError {
    err(format!("invalid argument #{n} to '{fname}' ({msg})"))
}

struct Fmt<'a> {
    f: &'a [u8],
    i: usize,
}

impl Fmt<'_> {
    fn peek(&self) -> u8 {
        self.f.get(self.i).copied().unwrap_or(0)
    }
    fn num(&mut self, df: i64) -> LResult<i64> {
        if !self.peek().is_ascii_digit() {
            return Ok(df);
        }
        let mut a: i64 = 0;
        loop {
            a = a * 10 + (self.peek() - b'0') as i64;
            self.i += 1;
            if !(self.peek().is_ascii_digit() && a <= (i32::MAX as i64 - 9) / 10) {
                break;
            }
        }
        if a > MAX_SIZE as i64 || self.peek().is_ascii_digit() {
            return Err(err("size specifier is too large"));
        }
        Ok(a)
    }
    fn num_limit(&mut self, df: i64) -> LResult<usize> {
        let sz = self.num(df)?;
        if sz > MAX_INT_SIZE as i64 || sz <= 0 {
            return Err(err(format!(
                "integral size ({sz}) out of limits [1,{MAX_INT_SIZE}]"
            )));
        }
        Ok(sz as usize)
    }
    fn option(&mut self, h: &mut Header) -> LResult<(K, usize)> {
        let opt = self.peek();
        self.i += 1;
        Ok(match opt {
            b'b' => (K::Int, 1),
            b'B' => (K::Uint, 1),
            b'h' => (K::Int, 2),
            b'H' => (K::Uint, 2),
            b'l' => (K::Int, 8),
            b'L' => (K::Uint, 8),
            b'j' => (K::Int, 4),
            b'J' | b'T' => (K::Uint, 4),
            b'f' => (K::Float, 4),
            b'd' | b'n' => (K::Float, 8),
            b'i' => (K::Int, self.num_limit(4)?),
            b'I' => (K::Uint, self.num_limit(4)?),
            b's' => (K::Str, self.num_limit(4)?),
            b'c' => {
                let n = self.num(-1)?;
                if n == -1 {
                    return Err(err("missing size for format option 'c'"));
                }
                (K::Char, n as usize)
            }
            b'z' => (K::Zstr, 0),
            b'x' => (K::Padding, 1),
            b'X' => (K::PadAlign, 0),
            b' ' => (K::Nop, 0),
            b'<' => {
                h.little = true;
                (K::Nop, 0)
            }
            b'>' => {
                h.little = false;
                (K::Nop, 0)
            }
            b'=' => {
                h.little = cfg!(target_endian = "little");
                (K::Nop, 0)
            }
            b'!' => {
                h.max_align = self.num_limit(MAX_ALIGN as i64)?;
                (K::Nop, 0)
            }
            c => return Err(err(format!("invalid format option '{}'", c as char))),
        })
    }
    /// The next option, its size and the padding to align it at `total`.
    fn details(&mut self, h: &mut Header, total: usize, fname: &str) -> LResult<(K, usize, usize)> {
        let (opt, size) = self.option(h)?;
        let mut align = size;
        if opt == K::PadAlign {
            if self.peek() == 0 {
                return Err(arg_err(fname, 1, "invalid next option for option 'X'"));
            }
            let (o, a) = self.option(h)?;
            align = a;
            if o == K::Char || align == 0 {
                return Err(arg_err(fname, 1, "invalid next option for option 'X'"));
            }
        }
        if align <= 1 || opt == K::Char {
            return Ok((opt, size, 0));
        }
        let align = align.min(h.max_align);
        if !align.is_power_of_two() {
            return Err(arg_err(fname, 1, "format asks for alignment not power of 2"));
        }
        Ok((opt, size, (align - (total & (align - 1))) & (align - 1)))
    }
    fn done(&self) -> bool {
        self.peek() == 0
    }
}

fn cstr(f: &[u8]) -> &[u8] {
    &f[..f.iter().position(|&c| c == 0).unwrap_or(f.len())]
}

fn header() -> Header {
    Header {
        little: cfg!(target_endian = "little"),
        max_align: 1,
    }
}

fn pack_int(out: &mut Vec<u8>, mut n: u64, little: bool, size: usize, neg: bool) {
    let mut buf = [0u8; MAX_INT_SIZE];
    for i in 0..size {
        let b = if i >= SZINT {
            if neg {
                0xff
            } else {
                0
            }
        } else {
            let b = n as u8;
            n >>= 8;
            b
        };
        buf[if little { i } else { size - 1 - i }] = b;
    }
    out.extend_from_slice(&buf[..size]);
}

pub fn pack(fmt: &[u8], args: &[Value]) -> LResult<Vec<u8>> {
    let mut f = Fmt { f: cstr(fmt), i: 0 };
    let mut h = header();
    let mut out = Vec::new();
    let mut arg = 1usize;
    let mut total = 0usize;
    while !f.done() {
        let (opt, size, pad) = f.details(&mut h, total, "pack")?;
        total += pad + size;
        out.resize(out.len() + pad, 0);
        arg += 1;
        let v = args.get(arg - 2).unwrap_or(&Value::Nil);
        let num = |v: &Value| {
            ops::to_number(v).ok_or_else(|| {
                arg_err("pack", arg, &format!("number expected, got {}", type_or_none(args, arg)))
            })
        };
        let string = |v: &Value| {
            ops::to_str_coerce(v).ok_or_else(|| {
                arg_err("pack", arg, &format!("string expected, got {}", type_or_none(args, arg)))
            })
        };
        match opt {
            K::Int => {
                let n = num(v)? as i64;
                if size < SZINT {
                    let lim = 1i64 << (size * 8 - 1);
                    if !(-lim <= n && n < lim) {
                        return Err(arg_err("pack", arg, "integer overflow"));
                    }
                }
                pack_int(&mut out, n as u64, h.little, size, n < 0);
            }
            K::Uint => {
                let n = num(v)? as i64;
                if size < SZINT && (n as u64) >= (1u64 << (size * 8)) {
                    return Err(arg_err("pack", arg, "unsigned overflow"));
                }
                pack_int(&mut out, n as u64, h.little, size, false);
            }
            K::Float => {
                let n = num(v)?;
                let mut b = if size == 4 {
                    (n as f32).to_le_bytes().to_vec()
                } else {
                    n.to_le_bytes().to_vec()
                };
                if !h.little {
                    b.reverse();
                }
                out.extend_from_slice(&b);
            }
            K::Char => {
                let s = string(v)?;
                if s.len() > size {
                    return Err(arg_err("pack", arg, "string longer than given size"));
                }
                out.extend_from_slice(&s);
                out.resize(out.len() + size - s.len(), 0);
            }
            K::Str => {
                let s = string(v)?;
                if size < 8 && s.len() as u64 >= 1u64 << (size * 8) {
                    return Err(arg_err("pack", arg, "string length does not fit in given size"));
                }
                pack_int(&mut out, s.len() as u64, h.little, size, false);
                out.extend_from_slice(&s);
                total += s.len();
            }
            K::Zstr => {
                let s = string(v)?;
                if s.contains(&0) {
                    return Err(arg_err("pack", arg, "string contains zeros"));
                }
                out.extend_from_slice(&s);
                out.push(0);
                total += s.len() + 1;
            }
            K::Padding => {
                out.push(0);
                arg -= 1;
            }
            K::PadAlign | K::Nop => arg -= 1,
        }
    }
    Ok(out)
}

fn type_or_none(args: &[Value], arg: usize) -> &'static str {
    args.get(arg - 2).map_or("no value", Value::type_name)
}

pub fn packsize(fmt: &[u8]) -> LResult<f64> {
    let mut f = Fmt { f: cstr(fmt), i: 0 };
    let mut h = header();
    let mut total = 0usize;
    while !f.done() {
        let (opt, size, pad) = f.details(&mut h, total, "packsize")?;
        if matches!(opt, K::Str | K::Zstr) {
            return Err(arg_err("packsize", 1, "variable-length format"));
        }
        let size = size + pad;
        if total > MAX_SIZE - size {
            return Err(arg_err("packsize", 1, "format result too large"));
        }
        total += size;
    }
    Ok(total as f64)
}

fn unpack_int(data: &[u8], little: bool, size: usize, signed: bool) -> LResult<i64> {
    let limit = size.min(SZINT);
    let at = |i: usize| data[if little { i } else { size - 1 - i }];
    let mut res: u64 = 0;
    for i in (0..limit).rev() {
        res = res << 8 | at(i) as u64;
    }
    if size < SZINT {
        if signed {
            let mask = 1u64 << (size * 8 - 1);
            res = (res ^ mask).wrapping_sub(mask);
        }
    } else if size > SZINT {
        let mask = if !signed || (res as i64) >= 0 { 0 } else { 0xff };
        for i in limit..size {
            if at(i) != mask {
                return Err(err(format!("{size}-byte integer does not fit into Lua Integer")));
            }
        }
    }
    Ok(res as i64)
}

pub fn unpack(fmt: &[u8], data: &[u8], pos: Index) -> LResult<Vec<Value>> {
    let mut f = Fmt { f: cstr(fmt), i: 0 };
    let mut h = header();
    let ld = data.len();
    let mut pos = pos.resolve(ld).max(0) as usize;
    if pos > ld {
        return Err(arg_err("unpack", 3, "initial position out of string"));
    }
    let mut out = Vec::new();
    while !f.done() {
        let (opt, size, pad) = f.details(&mut h, pos, "unpack")?;
        if pad + size > ld - pos {
            return Err(arg_err("unpack", 2, "data string too short"));
        }
        pos += pad;
        let d = &data[pos..];
        match opt {
            K::Int => out.push(Value::Num(unpack_int(d, h.little, size, true)? as f64)),
            K::Uint => out.push(Value::Num(unpack_int(d, h.little, size, false)? as u64 as f64)),
            K::Float => {
                let mut b = d[..size].to_vec();
                if !h.little {
                    b.reverse();
                }
                out.push(Value::Num(if size == 4 {
                    f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64
                } else {
                    f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
                }));
            }
            K::Char => out.push(Value::str(&d[..size])),
            K::Str => {
                let len = unpack_int(d, h.little, size, false)? as u64 as usize;
                if len > ld - pos - size {
                    return Err(arg_err("unpack", 2, "data string too short"));
                }
                out.push(Value::str(&d[size..size + len]));
                pos += len;
            }
            K::Zstr => {
                let len = d.iter().position(|&c| c == 0).unwrap_or(d.len());
                if pos + len >= ld {
                    return Err(arg_err("unpack", 2, "unfinished string for format 'z'"));
                }
                out.push(Value::str(&d[..len]));
                pos += len + 1;
            }
            K::PadAlign | K::Padding | K::Nop => {}
        }
        pos += size;
    }
    out.push(Value::Num((pos + 1) as f64));
    Ok(out)
}
