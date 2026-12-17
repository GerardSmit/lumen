//! Numeric format strings, `Parse` and `TryParse` with number styles, rounding, bit patterns and bit
//! counts: the CLR's public numeric members over the runtime's number text and bit intrinsics.
use super::calls::Fw;
use super::tx::{text, Rep, Tx};
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::{Intrinsic as I, Service};
use lumen_vm::bytecode::jit::llvm::dynamic::Const;

const EQ: u32 = 0;
const NE: u32 = 1;
const LT: u32 = 2;
const GT: u32 = 4;
const UNSIGNED: i64 = 1 << 8;
const FLOAT: i64 = 1 << 9;
const TRY: i64 = 1 << 10;
const INTEGER_STYLES: i64 = 7;
const FLOAT_STYLES: i64 = 0xe7;
const STYLES: &str = "System.Globalization.NumberStyles";
const SPAN_CHAR: &str = "System.ReadOnlySpan`1<char>";

enum Seg {
    Text(String),
    Hole { index: usize, align: Option<i64>, spec: Option<String> },
}

fn parse_template(template: &str) -> Result<Vec<Seg>, String> {
    let mut segs = Vec::new();
    let mut run = String::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => { chars.next(); run.push('{'); }
            '}' if chars.peek() == Some(&'}') => { chars.next(); run.push('}'); }
            '}' => return Err(format!("format string \"{template}\" with an unmatched brace")),
            '{' => {
                let mut field = String::new();
                let mut closed = false;
                for c in chars.by_ref() {
                    if c == '}' { closed = true; break; }
                    field.push(c);
                }
                if !closed { return Err(format!("format string \"{template}\" with an unclosed hole")); }
                let (head, spec) = field.split_once(':').map_or((field.as_str(), None), |(h, s)| (h, Some(s.to_string())));
                let (index, align) = head.split_once(',').map_or((head, None), |(i, a)| (i, Some(a)));
                let index = index.trim().parse::<usize>().map_err(|_| format!("format hole \"{field}\""))?;
                let align = match align {
                    Some(a) => Some(a.trim().parse::<i64>().map_err(|_| format!("format alignment \"{field}\""))?),
                    None => None,
                };
                if !run.is_empty() { segs.push(Seg::Text(std::mem::take(&mut run))); }
                segs.push(Seg::Hole { index, align, spec });
            }
            _ => run.push(c),
        }
    }
    if !run.is_empty() { segs.push(Seg::Text(run)); }
    Ok(segs)
}

/// The bit width, signedness and floatness a numeric type is formatted and parsed as.
fn owner_kind(owner: &str) -> Option<i64> {
    Some(match owner {
        "System.SByte" => 8,
        "System.Byte" => 8 | UNSIGNED,
        "System.Int16" => 16,
        "System.UInt16" => 16 | UNSIGNED,
        "System.Int32" => 32,
        "System.UInt32" => 32 | UNSIGNED,
        "System.Int64" => 64,
        "System.UInt64" => 64 | UNSIGNED,
        "System.Single" => 32 | FLOAT,
        "System.Double" => 64 | FLOAT,
        _ => return None,
    })
}

fn owner_rep(owner: &str) -> Option<Rep> {
    Some(match owner {
        "System.SByte" => Rep::I1,
        "System.Byte" => Rep::U1,
        "System.Int16" => Rep::I2,
        "System.UInt16" => Rep::U2,
        "System.Int32" => Rep::I4,
        "System.UInt32" => Rep::U4,
        "System.Int64" => Rep::I8,
        "System.UInt64" => Rep::U8,
        "System.Single" => Rep::R4,
        "System.Double" => Rep::R8,
        _ => return None,
    })
}

/// The kind of a value of a representation, or nothing when it is no number.
pub(super) fn rep_kind(rep: Rep) -> Option<i64> {
    Some(match rep {
        Rep::I1 => 8,
        Rep::U1 => 8 | UNSIGNED,
        Rep::I2 => 16,
        Rep::U2 => 16 | UNSIGNED,
        Rep::I4 => 32,
        Rep::U4 => 32 | UNSIGNED,
        Rep::I8 => 64,
        Rep::U8 => 64 | UNSIGNED,
        Rep::R4 => 32 | FLOAT,
        Rep::R8 => 64 | FLOAT,
        _ => return None,
    })
}

fn param_width(p: &str) -> Option<u32> {
    match p {
        "i4" | "u4" => Some(32),
        "i8" | "u8" => Some(64),
        _ => None,
    }
}

fn is_text(p: &str) -> bool {
    p == "string" || p == SPAN_CHAR
}

impl<'g, 'r> Tx<'g, 'r> {
    /// `R(dst)` = the number `R(value)` as text under the format `R(spec)` (nil for the general format).
    pub(super) fn format_number(&mut self, dst: usize, value: usize, spec: usize, kind: i64) {
        let p = self.tmp(3);
        self.copy(p, value);
        self.copy(p + 1, spec);
        self.load(p + 2, Const::Int(kind));
        self.intr(dst, I::NumberFormatPicture, p, 3);
    }

    /// Pads `R(piece)` to the width of a hole's alignment.
    fn align_piece(&mut self, piece: usize, width: i64) {
        if width == 0 { return; }
        let p = self.tmp(2);
        self.copy(p, piece);
        self.int32(p + 1, width.unsigned_abs().min(i32::MAX as u64) as i32);
        self.intr(piece, if width > 0 { I::TextPadStart } else { I::TextPadEnd }, p, 2);
    }

    /// `string.Format` over a template that is a literal with alignments or format specifications in
    /// its holes. The arguments follow the template, or are the elements of the array that does.
    pub(super) fn format_template(&mut self, a0: usize, n: usize, array: bool) -> Result<bool, String> {
        let Some(template) = self.lit(a0) else { return Ok(false) };
        if !template.contains(':') && !template.contains(',') { return Ok(false); }
        let segs = parse_template(&template)?;
        let special = segs.iter().any(|s| matches!(s, Seg::Hole { align, spec, .. } if align.is_some() || spec.is_some()));
        if !special { return Ok(false); }
        let (out, piece, value) = (self.tmp(1), self.tmp(1), self.tmp(1));
        self.load(out, text(""));
        for seg in segs {
            match seg {
                Seg::Text(t) => self.load(piece, text(&t)),
                Seg::Hole { index, align, spec } => {
                    if array {
                        let k = self.tmp(1);
                        self.int32(k, index as i32);
                        self.svc(Service::GetIndex, value, a0 + 1, k, 0);
                    } else {
                        if index + 1 >= n { return Err(format!("format hole {index} without an argument")); }
                        self.copy(value, a0 + 1 + index);
                    }
                    let (empty, end) = (self.label(), self.label());
                    self.branch_nil(value, true, empty);
                    match spec {
                        Some(s) => {
                            let k = self.tmp(1);
                            self.load(k, text(&s));
                            self.format_number(piece, value, k, 0);
                        }
                        None => {
                            self.copy(piece, value);
                            self.intr(piece, I::ToText, piece, 1);
                        }
                    }
                    self.jump(end);
                    self.bind(empty);
                    self.load(piece, text(""));
                    self.bind(end);
                    if let Some(w) = align { self.align_piece(piece, w); }
                }
            }
            self.concat_onto(out, piece);
        }
        self.copy(a0, out);
        Ok(true)
    }

    /// `R(dst)` = the text of the numbers in a `ReadOnlySpan<char>` or a string.
    fn parse_source(&mut self, dst: usize, src: usize, param: &str) {
        if param == SPAN_CHAR {
            self.span_to_text(dst, src);
        } else {
            self.copy(dst, src);
        }
    }

    fn number_parse(&mut self, dst: usize, text_reg: usize, styles: Option<usize>, kind: i64) {
        let p = self.tmp(3);
        self.copy(p, text_reg);
        match styles {
            Some(s) => self.copy(p + 1, s),
            None => self.load(p + 1, Const::Int(if kind & FLOAT != 0 { FLOAT_STYLES } else { INTEGER_STYLES })),
        }
        self.load(p + 2, Const::Int(kind));
        self.intr(dst, I::NumberParse, p, 3);
    }

    pub(super) fn numbers_framework(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let (owner, name) = (fw.owner.as_str(), fw.name.as_str());
        let ps: Vec<&str> = fw.params.iter().map(String::as_str).collect();
        if let Some(kind) = owner_kind(owner) {
            match (name, ps.as_slice()) {
                ("ToString", [f]) | ("ToString", [f, _]) if *f == "string" => {
                    self.format_number(a0, a0, a0 + 1, kind);
                    return Ok(true);
                }
                ("ToString", []) if fw.has_this => {
                    let nil = self.tmp(1);
                    self.load(nil, Const::Nil);
                    self.format_number(a0, a0, nil, kind);
                    return Ok(true);
                }
                ("ToString", ["System.IFormatProvider"]) => {
                    let nil = self.tmp(1);
                    self.load(nil, Const::Nil);
                    self.format_number(a0, a0, nil, kind);
                    return Ok(true);
                }
                ("TryFormat", [s, o, f, ..]) if fw.has_this && s.starts_with("System.Span`1<char>") && o.ends_with('&') && f.starts_with("System.ReadOnlySpan`1<char>") => {
                    let (spec, t, ok) = (self.tmp(1), self.tmp(1), self.tmp(1));
                    self.span_to_text(spec, a0 + 3);
                    self.format_number(t, a0, spec, kind);
                    self.store_text_in_span(ok, a0 + 1, a0 + 2, t);
                    self.copy(a0, ok);
                    return Ok(true);
                }
                ("Parse", [t, rest @ ..]) if is_text(t) => {
                    let styles = rest.iter().position(|p| *p == STYLES).map(|i| a0 + 1 + i);
                    let source = self.tmp(1);
                    self.parse_source(source, a0, t);
                    self.number_parse(a0, source, styles, kind);
                    if let Some(r) = fw.ret { self.normalize(a0, r); }
                    return Ok(true);
                }
                ("TryParse", [t, rest @ ..]) if is_text(t) && rest.last().is_some_and(|p| p.ends_with('&')) => {
                    let styles = rest.iter().position(|p| *p == STYLES).map(|i| a0 + 1 + i);
                    let rep = owner_rep(owner).ok_or("TryParse of an unknown number type")?;
                    let (source, r, bad, end) = (self.tmp(1), self.tmp(1), self.label(), self.label());
                    self.parse_source(source, a0, t);
                    self.number_parse(r, source, styles, kind | TRY);
                    self.branch_nil(r, true, bad);
                    self.store_through(a0 + n - 1, r);
                    self.int32(a0, 1);
                    self.jump(end);
                    self.bind(bad);
                    self.load(r, Self::default_const(rep));
                    self.store_through(a0 + n - 1, r);
                    self.int32(a0, 0);
                    self.bind(end);
                    return Ok(true);
                }
                _ => {}
            }
            if let Some(width) = owner_bit_width(owner) {
                if self.bit_count_member(fw, a0, name, width)? { return Ok(true); }
            }
        }
        match (owner, name, ps.as_slice()) {
            ("System.Math" | "System.MathF", "FusedMultiplyAdd", [_, _, _]) => {
                self.intr(a0, I::Fma, a0, 3);
                if let Some(r) = fw.ret { self.normalize(a0, r); }
            }
            ("System.Math" | "System.MathF", "Round", [_, d]) if *d == "i4" => {
                self.load(a0 + 2, Const::Int32(0));
                self.intr(a0, I::RoundDigits, a0, 3);
                if let Some(r) = fw.ret { self.normalize(a0, r); }
            }
            ("System.Math" | "System.MathF", "Round", [_, d, m]) if *d == "i4" && m.ends_with("MidpointRounding") => {
                self.intr(a0, I::RoundDigits, a0, 3);
                if let Some(r) = fw.ret { self.normalize(a0, r); }
            }
            ("System.Math" | "System.MathF", "Round", [_, m]) if m.ends_with("MidpointRounding") => {
                self.copy(a0 + 2, a0 + 1);
                self.int32(a0 + 1, 0);
                self.intr(a0, I::RoundDigits, a0, 3);
                if let Some(r) = fw.ret { self.normalize(a0, r); }
            }
            ("System.BitConverter", "DoubleToInt64Bits" | "DoubleToUInt64Bits", [_]) => {
                self.int32(a0 + 1, 64);
                self.intr(a0, I::FloatBits, a0, 2);
            }
            ("System.BitConverter", "SingleToInt32Bits" | "SingleToUInt32Bits", [_]) => {
                self.int32(a0 + 1, 32);
                self.intr(a0, I::FloatBits, a0, 2);
            }
            ("System.BitConverter", "Int64BitsToDouble" | "UInt64BitsToDouble", [_]) => {
                self.int32(a0 + 1, 64);
                self.intr(a0, I::FloatFromBits, a0, 2);
            }
            ("System.BitConverter", "Int32BitsToSingle" | "UInt32BitsToSingle", [_]) => {
                self.int32(a0 + 1, 32);
                self.intr(a0, I::FloatFromBits, a0, 2);
            }
            ("System.Numerics.BitOperations", _, [p, ..]) => {
                let Some(width) = param_width(p) else { return Ok(false) };
                return self.bit_count_member(fw, a0, name, width);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// `PopCount`, `LeadingZeroCount`, `TrailingZeroCount`, `Log2`, `IsPow2`, `RoundUpToPowerOf2` and the
    /// rotations over a value of `width` bits.
    fn bit_count_member(&mut self, fw: &Fw, a0: usize, name: &str, width: u32) -> Result<bool, String> {
        let signed = fw.params.first().is_some_and(|p| p.starts_with('i')) || fw.owner == "System.Int32" || fw.owner == "System.Int64";
        let wide = width == 64;
        match name {
            "PopCount" => self.intr(a0, I::BitPopCount, a0, 1),
            "LeadingZeroCount" => self.intr(a0, I::BitCountLeadingZeros, a0, 1),
            "TrailingZeroCount" => self.intr(a0, I::BitCountTrailingZeros, a0, 1),
            "Log2" => {
                let bits = self.tmp(1);
                self.intr(a0, I::BitCountLeadingZeros, a0, 1);
                self.int32(bits, width as i32 - 1);
                self.convert(a0, a0, abi::INT32, 0);
                self.arith(a0, bits, a0, 1);
                let (ok, c, zero) = (self.label(), self.tmp(1), self.tmp(1));
                self.int32(zero, 0);
                self.compare(c, a0, zero, LT);
                self.branch(c, false, ok);
                self.int32(a0, 0);
                self.bind(ok);
                return Ok(true);
            }
            "IsPow2" => {
                let (zero, t, c, no, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
                if wide { self.load(zero, Const::Int(0)); } else { self.int32(zero, 0); }
                self.compare(c, a0, zero, if signed { GT } else { NE });
                self.branch(c, false, no);
                let one = self.tmp(1);
                if wide { self.load(one, Const::Int(1)); } else { self.int32(one, 1); }
                self.arith(t, a0, one, 1);
                self.arith(t, a0, t, abi::ARITH_AND);
                self.compare(c, t, zero, EQ);
                self.branch(c, false, no);
                self.int32(a0, 1);
                self.jump(end);
                self.bind(no);
                self.int32(a0, 0);
                self.bind(end);
                return Ok(true);
            }
            "RoundUpToPowerOf2" => {
                let (one, zero, t, c, big, small, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label(), self.label());
                if wide { self.load(one, Const::Int(1)); self.load(zero, Const::Int(0)); } else { self.int32(one, 1); self.int32(zero, 0); }
                self.compare(c, a0, one, GT);
                self.branch(c, true, big);
                self.copy(a0, one);
                self.jump(end);
                self.bind(big);
                self.arith(t, a0, one, 1);
                self.intr(t, I::BitCountLeadingZeros, t, 1);
                self.convert(t, t, abi::INT32, 0);
                let bits = self.tmp(1);
                self.int32(bits, width as i32);
                self.arith(t, bits, t, 1);
                self.compare(c, t, bits, EQ);
                self.branch(c, false, small);
                self.copy(a0, zero);
                self.jump(end);
                self.bind(small);
                self.arith(a0, one, t, abi::ARITH_SHL);
                self.bind(end);
                return Ok(true);
            }
            "RotateLeft" | "RotateRight" if !wide => {
                self.intr(a0, if name == "RotateLeft" { I::BitRotateLeft } else { I::BitRotateRight }, a0, 2);
                self.convert(a0, a0, abi::INT32, 0);
                return Ok(true);
            }
            "RotateLeft" | "RotateRight" => {
                let (k, back, hi, lo, mask) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                self.load(mask, Const::Int32(63));
                self.arith(k, a0 + 1, mask, abi::ARITH_AND);
                self.int32(back, 64);
                self.arith(back, back, k, 1);
                self.arith(back, back, mask, abi::ARITH_AND);
                let (left, right) = if name == "RotateLeft" { (k, back) } else { (back, k) };
                self.arith(hi, a0, left, abi::ARITH_SHL);
                self.arith(lo, a0, right, abi::ARITH_USHR);
                self.arith(a0, hi, lo, abi::ARITH_OR);
                return Ok(true);
            }
            _ => return Ok(false),
        }
        self.convert(a0, a0, abi::INT32, 0);
        Ok(true)
    }
}

fn owner_bit_width(owner: &str) -> Option<u32> {
    match owner {
        "System.Int32" | "System.UInt32" => Some(32),
        "System.Int64" | "System.UInt64" => Some(64),
        _ => None,
    }
}
