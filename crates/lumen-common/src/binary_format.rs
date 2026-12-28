//! A binary packing format language: sized and signed integers, floats, counted
//! and zero terminated strings, padding and alignment, with either byte order.
//! `j`, `J` and `T` are 4 bytes, `l` and `L` are 8, and numbers are doubles.
use alloc::{format, string::String, vec::Vec};

const MAX_INT_SIZE: usize = 16;
const SZINT: usize = 8;
const MAX_ALIGN: usize = 8;
/// The largest packed size and count a format may name, as Lua 5.4 has it. A language with
/// smaller strings passes its own.
pub const MAX_SIZE: usize = i32::MAX as usize;

/// A failure. `argument` is the number of the argument at fault, when there is one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub argument: Option<usize>,
    pub message: String,
}

fn plain(message: impl Into<String>) -> Error {
    Error { argument: None, message: message.into() }
}

fn argument(n: usize, message: impl Into<String>) -> Error {
    Error { argument: Some(n), message: message.into() }
}

/// The kind of value a format option consumes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want {
    Number,
    Bytes,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Number(f64),
    /// An exact integer, for formats whose integers pass through 2^53.
    Integer(i128),
    Bytes(Vec<u8>),
}

/// A numeric item of a pack call.
enum Num {
    Float(f64),
    Int(i128),
}

impl Num {
    fn float(&self) -> f64 {
        match self {
            Num::Float(f) => *f,
            Num::Int(i) => *i as f64,
        }
    }
    fn wrapped(&self) -> i64 {
        match self {
            Num::Float(f) => *f as i64,
            Num::Int(i) => *i as i64,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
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

fn header() -> Header {
    Header { little: cfg!(target_endian = "little"), max_align: 1 }
}

struct Format<'a> {
    f: &'a [u8],
    i: usize,
    max: usize,
}

impl Format<'_> {
    fn peek(&self) -> u8 {
        self.f.get(self.i).copied().unwrap_or(0)
    }
    fn number(&mut self, default: i64) -> Result<i64, Error> {
        if !self.peek().is_ascii_digit() {
            return Ok(default);
        }
        let mut a: i64 = 0;
        loop {
            a = a * 10 + i64::from(self.peek() - b'0');
            self.i += 1;
            if !(self.peek().is_ascii_digit() && a <= (i64::from(i32::MAX) - 9) / 10) {
                break;
            }
        }
        if a > self.max as i64 || self.peek().is_ascii_digit() {
            return Err(plain("size specifier is too large"));
        }
        Ok(a)
    }
    fn integer_size(&mut self, default: i64) -> Result<usize, Error> {
        let size = self.number(default)?;
        if size > MAX_INT_SIZE as i64 || size <= 0 {
            return Err(plain(format!("integral size ({size}) out of limits [1,{MAX_INT_SIZE}]")));
        }
        Ok(size as usize)
    }
    fn option(&mut self, h: &mut Header) -> Result<(Kind, usize), Error> {
        let opt = self.peek();
        self.i += 1;
        Ok(match opt {
            b'b' => (Kind::Int, 1),
            b'B' => (Kind::Uint, 1),
            b'h' => (Kind::Int, 2),
            b'H' => (Kind::Uint, 2),
            b'l' => (Kind::Int, 8),
            b'L' => (Kind::Uint, 8),
            b'j' => (Kind::Int, 4),
            b'J' | b'T' => (Kind::Uint, 4),
            b'f' => (Kind::Float, 4),
            b'd' | b'n' => (Kind::Float, 8),
            b'i' => (Kind::Int, self.integer_size(4)?),
            b'I' => (Kind::Uint, self.integer_size(4)?),
            b's' => (Kind::Str, self.integer_size(4)?),
            b'c' => {
                let n = self.number(-1)?;
                if n == -1 {
                    return Err(plain("missing size for format option 'c'"));
                }
                (Kind::Char, n as usize)
            }
            b'z' => (Kind::Zstr, 0),
            b'x' => (Kind::Padding, 1),
            b'X' => (Kind::PadAlign, 0),
            b' ' => (Kind::Nop, 0),
            b'<' => {
                h.little = true;
                (Kind::Nop, 0)
            }
            b'>' => {
                h.little = false;
                (Kind::Nop, 0)
            }
            b'=' => {
                h.little = cfg!(target_endian = "little");
                (Kind::Nop, 0)
            }
            b'!' => {
                h.max_align = self.integer_size(MAX_ALIGN as i64)?;
                (Kind::Nop, 0)
            }
            c => return Err(plain(format!("invalid format option '{}'", c as char))),
        })
    }
    /// The next option, its size and the padding to align it at `total`.
    fn details(&mut self, h: &mut Header, total: usize) -> Result<(Kind, usize, usize), Error> {
        let (opt, size) = self.option(h)?;
        let mut align = size;
        if opt == Kind::PadAlign {
            if self.peek() == 0 {
                return Err(argument(1, "invalid next option for option 'X'"));
            }
            let (o, a) = self.option(h)?;
            align = a;
            if o == Kind::Char || align == 0 {
                return Err(argument(1, "invalid next option for option 'X'"));
            }
        }
        if align <= 1 || opt == Kind::Char {
            return Ok((opt, size, 0));
        }
        let align = align.min(h.max_align);
        if !align.is_power_of_two() {
            return Err(argument(1, "format asks for alignment not power of 2"));
        }
        Ok((opt, size, (align - (total & (align - 1))) & (align - 1)))
    }
    fn done(&self) -> bool {
        self.peek() == 0
    }
}

fn too_large() -> Error {
    argument(1, "format result too large")
}

fn terminated(f: &[u8]) -> &[u8] {
    &f[..f.iter().position(|&c| c == 0).unwrap_or(f.len())]
}

fn pack_int(out: &mut Vec<u8>, mut n: u64, little: bool, size: usize, negative: bool) {
    let mut buf = [0u8; MAX_INT_SIZE];
    for i in 0..size {
        let b = if i >= SZINT {
            if negative { 0xff } else { 0 }
        } else {
            let b = n as u8;
            n >>= 8;
            b
        };
        buf[if little { i } else { size - 1 - i }] = b;
    }
    out.extend_from_slice(&buf[..size]);
}

/// Pack the values `value(argument, kind)` supplies into at most `max` bytes. Argument numbers
/// count from 2: the format is argument 1. A value error is the text of its message.
pub fn pack(fmt: &[u8], max: usize, mut value: impl FnMut(usize, Want) -> Result<Item, String>) -> Result<Vec<u8>, Error> {
    let mut f = Format { f: terminated(fmt), i: 0, max };
    let mut h = header();
    let mut out = Vec::new();
    let mut arg = 1usize;
    let mut total = 0usize;
    while !f.done() {
        let (opt, size, pad) = f.details(&mut h, total)?;
        if pad + size > max.saturating_sub(out.len()) {
            return Err(too_large());
        }
        total += pad + size;
        out.resize(out.len() + pad, 0);
        arg += 1;
        let mut number = |arg: usize| match value(arg, Want::Number) {
            Ok(Item::Number(n)) => Ok(Num::Float(n)),
            Ok(Item::Integer(n)) => Ok(Num::Int(n)),
            Ok(Item::Bytes(_)) => Err(argument(arg, "number expected")),
            Err(m) => Err(argument(arg, m)),
        };
        match opt {
            Kind::Int => {
                let num = number(arg)?;
                let n = num.wrapped();
                if let Num::Int(i) = num {
                    let limit = 1i128 << (size.min(SZINT) * 8 - 1);
                    if !(-limit <= i && i < limit) {
                        return Err(argument(arg, "integer overflow"));
                    }
                } else if size < SZINT {
                    let limit = 1i64 << (size * 8 - 1);
                    if !(-limit <= n && n < limit) {
                        return Err(argument(arg, "integer overflow"));
                    }
                }
                pack_int(&mut out, n as u64, h.little, size, n < 0);
            }
            Kind::Uint => {
                let num = number(arg)?;
                let n = num.wrapped();
                if let Num::Int(i) = num {
                    if i < 0 || i >= 1i128 << (size.min(SZINT) * 8) {
                        return Err(argument(arg, "unsigned overflow"));
                    }
                } else if size < SZINT && (n as u64) >= (1u64 << (size * 8)) {
                    return Err(argument(arg, "unsigned overflow"));
                }
                pack_int(&mut out, n as u64, h.little, size, false);
            }
            Kind::Float => {
                let n = number(arg)?.float();
                let mut b = if size == 4 { (n as f32).to_le_bytes().to_vec() } else { n.to_le_bytes().to_vec() };
                if !h.little {
                    b.reverse();
                }
                out.extend_from_slice(&b);
            }
            Kind::Char | Kind::Str | Kind::Zstr => {
                let s = match value(arg, Want::Bytes) {
                    Ok(Item::Bytes(b)) => b,
                    Ok(Item::Number(_) | Item::Integer(_)) => return Err(argument(arg, "string expected")),
                    Err(m) => return Err(argument(arg, m)),
                };
                if opt != Kind::Char && s.len() + size.max(1) > max.saturating_sub(out.len()) {
                    return Err(too_large());
                }
                match opt {
                    Kind::Char => {
                        if s.len() > size {
                            return Err(argument(arg, "string longer than given size"));
                        }
                        out.extend_from_slice(&s);
                        out.resize(out.len() + size - s.len(), 0);
                    }
                    Kind::Str => {
                        if size < 8 && s.len() as u64 >= 1u64 << (size * 8) {
                            return Err(argument(arg, "string length does not fit in given size"));
                        }
                        pack_int(&mut out, s.len() as u64, h.little, size, false);
                        out.extend_from_slice(&s);
                        total += s.len();
                    }
                    _ => {
                        if s.contains(&0) {
                            return Err(argument(arg, "string contains zeros"));
                        }
                        out.extend_from_slice(&s);
                        out.push(0);
                        total += s.len() + 1;
                    }
                }
            }
            Kind::Padding => {
                out.push(0);
                arg -= 1;
            }
            Kind::PadAlign | Kind::Nop => arg -= 1,
        }
    }
    Ok(out)
}

/// The size of the packed data, for a format without variable length options.
pub fn size(fmt: &[u8], max: usize) -> Result<usize, Error> {
    let mut f = Format { f: terminated(fmt), i: 0, max };
    let mut h = header();
    let mut total = 0usize;
    while !f.done() {
        let (opt, size, pad) = f.details(&mut h, total)?;
        if matches!(opt, Kind::Str | Kind::Zstr) {
            return Err(argument(1, "variable-length format"));
        }
        let size = size + pad;
        if total > max - size.min(max) || size > max {
            return Err(too_large());
        }
        total += size;
    }
    Ok(total)
}

fn unpack_int(data: &[u8], little: bool, size: usize, signed: bool) -> Result<i64, Error> {
    let limit = size.min(SZINT);
    let at = |i: usize| data[if little { i } else { size - 1 - i }];
    let mut res: u64 = 0;
    for i in (0..limit).rev() {
        res = res << 8 | u64::from(at(i));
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
                return Err(plain(format!("{size}-byte integer does not fit into Lua Integer")));
            }
        }
    }
    Ok(res as i64)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    Number(f64),
    Integer(i128),
    Bytes(Vec<u8>),
}

/// Unpack from the zero based position `pos`. Returns the values and the
/// zero based position after the last byte read.
pub fn unpack(fmt: &[u8], max: usize, data: &[u8], pos: usize) -> Result<(Vec<Out>, usize), Error> {
    unpack_with(fmt, max, data, pos, false)
}

/// [`unpack`] with integers as [`Out::Integer`], exact up to 64 bits.
pub fn unpack_exact(fmt: &[u8], max: usize, data: &[u8], pos: usize) -> Result<(Vec<Out>, usize), Error> {
    unpack_with(fmt, max, data, pos, true)
}

fn unpack_with(fmt: &[u8], max: usize, data: &[u8], pos: usize, exact: bool) -> Result<(Vec<Out>, usize), Error> {
    let mut f = Format { f: terminated(fmt), i: 0, max };
    let mut h = header();
    let ld = data.len();
    let mut pos = pos;
    if pos > ld {
        return Err(argument(3, "initial position out of string"));
    }
    let mut out = Vec::new();
    while !f.done() {
        let (opt, size, pad) = f.details(&mut h, pos)?;
        if pad + size > ld - pos {
            return Err(argument(2, "data string too short"));
        }
        pos += pad;
        let d = &data[pos..];
        match opt {
            Kind::Int => {
                let n = unpack_int(d, h.little, size, true)?;
                out.push(if exact { Out::Integer(i128::from(n)) } else { Out::Number(n as f64) });
            }
            Kind::Uint => {
                let n = unpack_int(d, h.little, size, false)? as u64;
                out.push(if exact { Out::Integer(i128::from(n)) } else { Out::Number(n as f64) });
            }
            Kind::Float => {
                let mut b = d[..size].to_vec();
                if !h.little {
                    b.reverse();
                }
                out.push(Out::Number(if size == 4 {
                    f64::from(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                } else {
                    f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
                }));
            }
            Kind::Char => out.push(Out::Bytes(d[..size].to_vec())),
            Kind::Str => {
                let len = unpack_int(d, h.little, size, false)? as u64 as usize;
                if len > ld - pos - size {
                    return Err(argument(2, "data string too short"));
                }
                out.push(Out::Bytes(d[size..size + len].to_vec()));
                pos += len;
            }
            Kind::Zstr => {
                let len = d.iter().position(|&c| c == 0).unwrap_or(d.len());
                if pos + len >= ld {
                    return Err(argument(2, "unfinished string for format 'z'"));
                }
                out.push(Out::Bytes(d[..len].to_vec()));
                pos += len + 1;
            }
            Kind::PadAlign | Kind::Padding | Kind::Nop => {}
        }
        pos += size;
    }
    Ok((out, pos))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut args = [Item::Number(-2.0), Item::Bytes(b"hi".to_vec()), Item::Number(1.5)].into_iter();
        let data = pack(b"<i2s1d", MAX_SIZE, |_, _| args.next().ok_or_else(|| String::from("missing"))).unwrap();
        let (out, end) = unpack(b"<i2s1d", MAX_SIZE, &data, 0).unwrap();
        assert_eq!(out, [Out::Number(-2.0), Out::Bytes(b"hi".to_vec()), Out::Number(1.5)]);
        assert_eq!(end, data.len());
        assert_eq!(size(b"<i2d", MAX_SIZE), Ok(10));
        assert!(size(b"c1073741824c1", 1 << 30).is_err());
        assert!(size(b"s", MAX_SIZE).is_err());
    }
}
