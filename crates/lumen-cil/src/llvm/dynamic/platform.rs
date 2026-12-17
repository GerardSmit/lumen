//! Platform services over inert or list-backed values: encodings, `BitConverter`, `BinaryPrimitives`,
//! base-16 and base-64 text, cultures, `StringComparer`, `StringReader`, formatted enum names and the
//! `IFormatProvider` overloads of `string.Format`, `ToUpper` and `ToLower`.
//!
//! An `Encoding`, a `CultureInfo` and a `StringComparer` are each one integer: the encoding number of
//! `TextToBytes`, 0, and the `StringComparison` the comparer stands for. A `StringReader` is the list
//! `[text, position]`.
use super::calls::Fw;
use super::tx::{Rep, Tx};
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::Intrinsic as I;
use lumen_vm::ir::{run, Arith, Compare, Const, Narrow, Op};

const UNSIGNED: i64 = 1 << 8;
const FLOAT: i64 = 1 << 9;
const BIG: i64 = 1 << 11;
const ENUM: i64 = 1 << 12;
const SPAN_CHAR: &str = "System.ReadOnlySpan`1<char>";
const BASE16: i64 = 0;
const BASE64: i64 = 1;
const DASHED: i64 = 2;

fn param_kind(p: &str) -> Option<i64> {
    Some(match p {
        "i1" => 8,
        "u1" => 8 | UNSIGNED,
        "i2" => 16,
        "u2" | "char" => 16 | UNSIGNED,
        "i4" => 32,
        "u4" => 32 | UNSIGNED,
        "i8" => 64,
        "u8" => 64 | UNSIGNED,
        "r4" => 32 | FLOAT,
        "r8" => 64 | FLOAT,
        _ => return None,
    })
}

fn type_kind(name: &str) -> Option<i64> {
    Some(match name {
        "Int16" => 16,
        "UInt16" => 16 | UNSIGNED,
        "Int32" => 32,
        "UInt32" => 32 | UNSIGNED,
        "Int64" => 64,
        "UInt64" => 64 | UNSIGNED,
        "Single" => 32 | FLOAT,
        "Double" => 64 | FLOAT,
        _ => return None,
    })
}

fn is_bytes(p: &str) -> bool {
    p == "u1[]" || p.starts_with("System.ReadOnlySpan`1<u1>") || p.starts_with("System.Span`1<u1>")
}

fn is_span(p: &str) -> bool {
    p.starts_with("System.ReadOnlySpan`1<") || p.starts_with("System.Span`1<")
}

fn encoding_number(getter: &str) -> Option<i32> {
    Some(match getter {
        "get_UTF8" | "get_Default" => 0,
        "get_ASCII" => 1,
        "get_Unicode" => 2,
        "get_BigEndianUnicode" => 3,
        "get_UTF32" => 4,
        "get_Latin1" => 6,
        _ => return None,
    })
}

fn comparison_number(getter: &str) -> Option<i32> {
    Some(match getter {
        "get_CurrentCulture" => 0,
        "get_CurrentCultureIgnoreCase" => 1,
        "get_InvariantCulture" => 2,
        "get_InvariantCultureIgnoreCase" => 3,
        "get_Ordinal" => 4,
        "get_OrdinalIgnoreCase" => 5,
        _ => return None,
    })
}

impl<'g, 'r> Tx<'g, 'r> {
    /// `R(dst)` = the bytes in `R(src)` as a list, when it is a span.
    fn byte_list(&mut self, reg: usize, param: &str) {
        if is_span(param) {
            let t = self.tmp(1);
            self.span_to_list(t, reg);
            self.copy(reg, t);
        }
    }

    fn number_call(&mut self, dst: usize, id: I, args: &[usize], kind: i64) {
        let p = self.tmp(args.len() + 1);
        for (i, &a) in args.iter().enumerate() { self.copy(p + i, a); }
        self.constant(p + args.len(), Const::Int(kind));
        self.library(dst, id, run(p, args.len() + 1));
    }

    /// The text `R(reg)` holds for a text-like parameter.
    fn text_param(&mut self, reg: usize, param: &str) {
        match param {
            "char[]" => {
                let t = self.tmp(1);
                self.array_to_text(t, reg);
                self.copy(reg, t);
            }
            SPAN_CHAR => {
                let t = self.tmp(1);
                self.span_to_text(t, reg);
                self.copy(reg, t);
            }
            _ => {}
        }
    }

    fn write_bytes(&mut self, span: usize, bytes: usize) {
        let (arr, start, len, count, zero, c, ok) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label());
        self.span_part(arr, span, super::span::ARRAY);
        self.span_part(start, span, super::span::START);
        self.span_part(len, span, super::span::LENGTH);
        self.emit(Op::Length { dst: count, src: bytes });
        self.convert(count, count, abi::INT32, Narrow::Wrap);
        self.int32(zero, 0);
        self.compare(c, Compare::Gt, count, len);
        self.branch(c, false, ok);
        self.fail(lumen_vm::aot_abi::BOUNDS);
        self.bind(ok);
        self.move_run(arr, start, bytes, zero, count);
    }

    /// The key a field of a framework struct is stored under, found on the real type.
    pub(super) fn real_field(&mut self, ty: &'static str, field: &str) -> String {
        let guess = format!("{ty}::{field}");
        let Ok(t) = self.g.rt.ts.known_type(ty) else { return guess };
        for f in self.g.rt.ts.ty(t).fields.clone() {
            let n = self.g.rt.ts.field(f).name.to_string();
            if n == field || n == format!("<{field}>k__BackingField") { return self.field_name(f); }
        }
        guess
    }

    /// `R(dst)` = the text of the struct in `R(recv)` of a type formatted by the runtime, or false for other types.
    pub(super) fn wide_text(&mut self, dst: usize, recv: usize, owner: &str, spec: Option<usize>) -> bool {
        let (r, p) = (self.tmp(1), self.tmp(5));
        self.copy(r, recv);
        match owner {
            "System.TimeSpan" => {
                let k = self.real_field("System.TimeSpan", "_ticks");
                self.get_field(p, r, &k);
                self.library(dst, I::TimeSpanFormat, [p]);
            }
            "System.Half" => {
                let k = self.real_field("System.Half", "_value");
                self.get_field(p, r, &k);
                match spec {
                    Some(s) => self.copy(p + 1, s),
                    None => self.constant(p + 1, Const::Nil),
                }
                self.constant(p + 2, Const::Int(16 | FLOAT));
                self.library(dst, I::NumberFormatPicture, [p, p + 1, p + 2]);
            }
            "System.Decimal" => {
                self.constant(p, Const::Int(1));
                for (i, f) in ["_flags", "_hi32", "_lo64"].into_iter().enumerate() {
                    let k = self.real_field("System.Decimal", f);
                    self.get_field(p + 1 + i, r, &k);
                }
                if let Some(s) = spec { self.copy(p + 4, s); }
                self.library(dst, I::WideNumberFormat, run(p, if spec.is_some() { 5 } else { 4 }));
            }
            "System.Int128" | "System.UInt128" => {
                let ty = if owner == "System.Int128" { "System.Int128" } else { "System.UInt128" };
                let (upper, lower) = (self.real_field(ty, "_upper"), self.real_field(ty, "_lower"));
                self.constant(p, Const::Int(if owner == "System.Int128" { 2 } else { 3 }));
                self.constant(p + 1, Const::Int(0));
                self.get_field(p + 2, r, &upper);
                self.get_field(p + 3, r, &lower);
                if let Some(s) = spec { self.copy(p + 4, s); }
                self.library(dst, I::WideNumberFormat, run(p, if spec.is_some() { 5 } else { 4 }));
            }
            _ => return false,
        }
        true
    }

    /// `TryFormat`: copies the text in `R(text)` into the span `R(span)` and stores its length through the
    /// reference `R(written)`; `R(dst)` is whether it fitted.
    pub(super) fn store_text_in_span(&mut self, dst: usize, span: usize, written: usize, text_reg: usize) {
        let (src, room, len, zero, c, arr, start, fits, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
        self.text_to_array(src, text_reg);
        self.emit(Op::Length { dst: len, src });
        self.convert(len, len, abi::INT32, Narrow::Wrap);
        self.span_part(room, span, super::span::LENGTH);
        self.compare(c, Compare::Gt, len, room);
        self.branch(c, false, fits);
        self.int32(zero, 0);
        self.store_through(written, zero);
        self.int32(dst, 0);
        self.jump(end);
        self.bind(fits);
        self.span_part(arr, span, super::span::ARRAY);
        self.span_part(start, span, super::span::START);
        self.int32(zero, 0);
        self.move_run(arr, start, src, zero, len);
        self.store_through(written, len);
        self.int32(dst, 1);
        self.bind(end);
    }

    /// `Enum.ToString(format)` on a boxed enum of a type the call does not name: the enum is found by its class.
    fn enum_format_by_class(&mut self, a0: usize) -> Result<(), String> {
        self.g.type_facts = true;
        let (table, row, p, v, k, c, general, end) = (self.tmp(1), self.tmp(1), self.tmp(3), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
        self.get_global(table, super::typeinfo::ENUMS_GLOBAL);
        self.copy(p, table);
        self.get_type_name(p + 1, a0);
        self.constant(p + 2, Const::Nil);
        self.library(row, I::MapGet, [p, p + 1, p + 2]);
        let (to_text, kind, wrapper) = (self.tmp(1), self.tmp(1), self.tmp(1));
        self.element(to_text, row, 3);
        self.element(kind, row, 4);
        self.copy(wrapper, a0);
        self.get_field(v, wrapper, "v");
        self.branch_nil(a0 + 1, true, general);
        for g in ["G", "g", "F", "f"] {
            self.constant(k, Const::text(g));
            self.compare(c, Compare::Eq, a0 + 1, k);
            self.branch(c, true, general);
        }
        let q = self.tmp(3);
        self.copy(q, v);
        self.copy(q + 1, a0 + 1);
        self.copy(q + 2, kind);
        self.library(a0, I::NumberFormatPicture, [q, q + 1, q + 2]);
        self.jump(end);
        self.bind(general);
        self.call_value(to_text, &[wrapper], Some(a0));
        self.bind(end);
        Ok(())
    }

    /// `R(obj)` = a decimal of value zero.
    fn zero_decimal(&mut self, obj: usize, ty: crate::types::TypeId) {
        let zero = self.tmp(1);
        self.int32(zero, 0);
        let key = self.real_field("System.Decimal", "_flags");
        let _ = self.new_instance(obj, ty, abi::VALUE);
        self.set_field(obj, &key, zero);
    }

    /// `R(dst)` = the text of the code point in `R(cp)`.
    fn code_point_text(&mut self, dst: usize, cp: usize) {
        let (c, k, wide, end, u) = (self.tmp(1), self.tmp(1), self.label(), self.label(), self.tmp(2));
        let v = self.tmp(1);
        self.convert(v, cp, abi::INT, Narrow::Wrap);
        self.constant(k, Const::Int(0x10000));
        self.compare(c, Compare::Ge, v, k);
        self.branch(c, true, wide);
        self.library(dst, I::TextFromUnits, [v]);
        self.jump(end);
        self.bind(wide);
        self.binary(v, Arith::Sub, v, Const::Int(0x10000));
        self.copy(u, v);
        self.binary(u, Arith::UShr, u, Const::Int(10));
        self.binary(u, Arith::Add, u, Const::Int(0xd800));
        self.binary(u + 1, Arith::And, v, Const::Int(0x3ff));
        self.binary(u + 1, Arith::Add, u + 1, Const::Int(0xdc00));
        self.library(dst, I::TextFromUnits, [u, u + 1]);
        self.bind(end);
    }

    /// `R(dst)` = the text of an `Index` struct in `R(index)`.
    fn index_text(&mut self, dst: usize, index: usize) {
        let (v, zero, c, from_end, end, hat) = (self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label(), self.tmp(2));
        let key = self.real_field("System.Index", "_value");
        self.get_field(v, index, &key);
        self.convert(v, v, abi::INT32, Narrow::Wrap);
        self.int32(zero, 0);
        self.compare(c, Compare::Lt, v, zero);
        self.branch(c, true, from_end);
        self.copy(dst, v);
        self.library(dst, I::ToText, [dst]);
        self.jump(end);
        self.bind(from_end);
        self.int32(zero, -1);
        self.binary(v, Arith::Sub, zero, v);
        self.library(hat + 1, I::ToText, [v]);
        self.constant(hat, Const::text("^"));
        self.emit(Op::Concat { dst, parts: vec![hat, hat + 1] });
        self.bind(end);
    }

    pub(super) fn platform_framework(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let (owner, name) = (fw.owner.as_str(), fw.name.as_str());
        let ps: Vec<&str> = fw.params.iter().map(String::as_str).collect();
        match (owner, name, ps.as_slice()) {
            ("System.Decimal" | "System.Int128" | "System.UInt128" | "System.TimeSpan" | "System.Half", "ToString", rest) if fw.has_this => {
                let spec = if matches!(rest.first(), Some(&"string")) { Some(a0 + 1) } else { None };
                if !self.wide_text(a0, a0, owner, spec) { return Ok(false); }
            }
            (_, "get_IsHardwareAccelerated" | "get_IsSupported", []) if !fw.has_this && (owner.starts_with("System.Runtime.Intrinsics") || owner.starts_with("System.Numerics.Vector") || owner.starts_with("System.Numerics.BitOperations")) => self.constant(a0, Const::Bool(false)),
            ("System.Char", "ConvertFromUtf32", ["i4"]) if !fw.has_this => self.code_point_text(a0, a0),
            ("System.Text.Rune", "ToString", []) if fw.has_this => {
                let r = self.tmp(1);
                let k = self.real_field("System.Text.Rune", "_value");
                self.get_field(r, a0, &k);
                self.code_point_text(a0, r);
            }
            ("System.DateTime", "ToString", rest) if fw.has_this && matches!(rest, [] | ["string"] | ["System.IFormatProvider"] | ["string", "System.IFormatProvider"]) => {
                let p = self.tmp(2);
                let k = self.real_field("System.DateTime", "_dateData");
                self.get_field(p, a0, &k);
                if rest.first() == Some(&"string") { self.copy(p + 1, a0 + 1); }
                self.library(a0, I::DateTimeFormat, run(p, if rest.first() == Some(&"string") { 2 } else { 1 }));
            }
            ("System.String", "Create", ["i4", _, d]) if !fw.has_this && d.contains("SpanAction") => {
                let (arr, zero, span, w, t) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(3), self.tmp(1));
                self.emit(Op::NewFilled { dst: arr, count: a0, fill: Const::Int32(0) });
                self.int32(zero, 0);
                self.span_make(span, arr, zero, a0);
                self.copy(w, a0 + 2);
                self.copy(w + 1, span);
                self.copy(w + 2, a0 + 1);
                self.invoke_delegate(w, 3, false);
                self.array_to_text(t, arr);
                self.copy(a0, t);
            }
            ("System.String", "CreateFromChar", ["char"]) if !fw.has_this => self.library(a0, I::TextFromUnits, [a0]),
            ("System.String", "CreateFromChar", ["char", "char"]) if !fw.has_this => self.library(a0, I::TextFromUnits, [a0, a0 + 1]),
            ("System.String", "Normalize" | "IsNormalized", _) if !cfg!(feature = "aot-normalize") => {
                return Err("String.Normalize needs the normalization tables: build the compiler with the llvm-dynamic-normalize feature and the runtime with dynamic-normalize".into());
            }
            ("System.String", "Normalize", rest) if fw.has_this && matches!(rest, [] | ["System.Text.NormalizationForm"]) => {
                let p = self.tmp(2);
                self.copy(p, a0);
                if rest.is_empty() { self.int32(p + 1, 1); } else { self.convert(p + 1, a0 + 1, abi::INT, Narrow::Wrap); }
                self.library(a0, I::TextNormalize, [p, p + 1]);
            }
            ("System.String", "IsNormalized", rest) if fw.has_this && matches!(rest, [] | ["System.Text.NormalizationForm"]) => {
                let (p, t, c) = (self.tmp(2), self.tmp(1), self.tmp(1));
                self.copy(p, a0);
                if rest.is_empty() { self.int32(p + 1, 1); } else { self.convert(p + 1, a0 + 1, abi::INT, Narrow::Wrap); }
                self.library(t, I::TextNormalize, [p, p + 1]);
                self.compare(c, Compare::Eq, t, a0);
                self.convert(a0, c, abi::INT32, Narrow::Wrap);
            }
            ("System.Runtime.InteropServices.Marshal", "GetLastPInvokeError" | "GetLastWin32Error", []) => {
                let (g, end) = (self.tmp(1), self.label());
                self.get_global(g, "$lastError");
                self.copy(a0, g);
                self.branch_nil(a0, false, end);
                self.int32(a0, 0);
                self.bind(end);
            }
            ("System.Runtime.InteropServices.Marshal", "SetLastPInvokeError" | "SetLastSystemError", ["i4"]) => self.set_global("$lastError", a0),
            ("System.BitConverter", "get_IsLittleEndian", []) => self.int32(a0, 1),
            ("System.Char", name @ ("IsPunctuation" | "IsSymbol" | "IsSeparator" | "IsNumber" | "IsControl" | "IsSurrogate" | "IsHighSurrogate" | "IsLowSurrogate" | "GetNumericValue"), [p, rest @ ..])
                if !fw.has_this && (*p == "char" && rest.is_empty() || *p == "string" && rest == ["i4"]) =>
            {
                if *p == "string" {
                    let q = self.tmp(2);
                    self.copy(q, a0);
                    self.copy(q + 1, a0 + 1);
                    self.library(a0, I::TextUnitAt, [q, q + 1]);
                }
                if name == "GetNumericValue" {
                    self.library(a0, I::CharNumericValue, [a0]);
                } else {
                    let class = match name { "IsPunctuation" => 0, "IsSymbol" => 1, "IsSeparator" => 2, "IsNumber" => 3, "IsControl" => 4, "IsSurrogate" => 5, "IsHighSurrogate" => 6, _ => 7 };
                    let q = self.tmp(2);
                    self.convert(q, a0, abi::INT, Narrow::Wrap);
                    self.int32(q + 1, class);
                    self.library(a0, I::CharClass, [q, q + 1]);
                }
            }
            ("System.String", "CopyTo" | "TryCopyTo", [p]) if fw.has_this && p.starts_with("System.Span`1<char>") => {
                let (src, len, room, c, arr, start, zero, fits, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
                self.text_to_array(src, a0);
                self.emit(Op::Length { dst: len, src });
                self.convert(len, len, abi::INT32, Narrow::Wrap);
                self.span_part(room, a0 + 1, super::span::LENGTH);
                self.compare(c, Compare::Gt, len, room);
                self.branch(c, false, fits);
                if name == "CopyTo" {
                    self.throw_new("System.ArgumentException", "Destination is too short.");
                } else {
                    self.int32(a0, 0);
                    self.jump(end);
                }
                self.bind(fits);
                self.span_part(arr, a0 + 1, super::span::ARRAY);
                self.span_part(start, a0 + 1, super::span::START);
                self.int32(zero, 0);
                self.move_run(arr, start, src, zero, len);
                if name == "TryCopyTo" { self.int32(a0, 1); }
                self.bind(end);
            }
            ("System.Decimal", op @ ("Parse" | "TryParse"), [t, rest @ ..]) if !fw.has_this && (*t == "string" || *t == SPAN_CHAR) => {
                let attempt = op == "TryParse";
                let ty = self.g.rt.ts.known_type("System.Decimal")?;
                let (source, styles, row, obj, p, bad, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(3), self.label(), self.label());
                if *t == SPAN_CHAR { self.span_to_text(source, a0); } else { self.copy(source, a0); }
                match rest.iter().position(|q| q.ends_with("NumberStyles")) {
                    Some(i) => self.copy(styles, a0 + 1 + i),
                    None => self.constant(styles, Const::Int(0x6f)),
                }
                self.copy(p, source);
                self.copy(p + 1, styles);
                self.constant(p + 2, Const::Int(i64::from(attempt)));
                self.library(row, I::DecimalParse, [p, p + 1, p + 2]);
                if attempt { self.branch_nil(row, true, bad); }
                self.new_instance(obj, ty, abi::VALUE)?;
                for (i, f) in ["_flags", "_hi32", "_lo64"].into_iter().enumerate() {
                    let (key, v) = (self.real_field("System.Decimal", f), self.tmp(1));
                    self.element(v, row, i as i32);
                    self.set_field(obj, &key, v);
                }
                if attempt {
                    self.store_through(a0 + n - 1, obj);
                    self.int32(a0, 1);
                    self.jump(end);
                    self.bind(bad);
                    self.zero_decimal(obj, ty);
                    self.store_through(a0 + n - 1, obj);
                    self.int32(a0, 0);
                    self.bind(end);
                } else {
                    self.copy(a0, obj);
                }
            }
            ("System.Index", "ToString", []) if fw.has_this => self.index_text(a0, a0),
            ("System.Range", "ToString", []) if fw.has_this => {
                let (r, p) = (self.tmp(1), self.tmp(3));
                self.copy(r, a0);
                let (start, end_key) = (self.real_field("System.Range", "Start"), self.real_field("System.Range", "End"));
                self.get_field(p, r, &start);
                self.get_field(p + 2, r, &end_key);
                self.index_text(p, p);
                self.index_text(p + 2, p + 2);
                self.constant(p + 1, Const::text(".."));
                self.emit(Op::Concat { dst: a0, parts: vec![p, p + 1, p + 2] });
            }
            ("System.Text.Encoding", g, []) if encoding_number(g).is_some() => self.int32(a0, encoding_number(g).unwrap_or(0)),
            ("System.Text.Encoding", "GetBytes", [p]) if fw.has_this => {
                self.text_param(a0 + 1, p);
                let t = self.tmp(2);
                self.copy(t, a0 + 1);
                self.copy(t + 1, a0);
                self.library(a0, I::TextToBytes, [t, t + 1]);
            }
            ("System.Text.Encoding", "GetByteCount", [p]) if fw.has_this => {
                self.text_param(a0 + 1, p);
                let t = self.tmp(2);
                self.copy(t, a0 + 1);
                self.copy(t + 1, a0);
                self.library(a0, I::TextToBytes, [t, t + 1]);
                self.emit(Op::Length { dst: a0, src: a0 });
                self.convert(a0, a0, abi::INT32, Narrow::Wrap);
            }
            ("System.Text.Encoding", "GetString", [p, rest @ ..]) if fw.has_this && is_bytes(p) => {
                self.byte_list(a0 + 1, p);
                let t = self.tmp(4);
                self.copy(t, a0 + 1);
                self.copy(t + 1, a0);
                if rest.len() == 2 {
                    self.copy(t + 2, a0 + 2);
                    self.copy(t + 3, a0 + 3);
                }
                self.library(a0, I::TextFromBytes, run(t, if rest.len() == 2 { 4 } else { 2 }));
            }
            ("System.BitConverter", "GetBytes", [p]) if param_kind(p).is_some() => {
                let kind = param_kind(p).unwrap_or(32);
                self.number_call(a0, I::NumberToBytes, &[a0], kind);
            }
            ("System.BitConverter", n2, [b, rest @ ..]) if is_bytes(b) && n2.starts_with("To") && n2 != "ToString" => {
                let kind = match &n2[2..] {
                    "Int16" => 16,
                    "UInt16" | "Char" => 16 | UNSIGNED,
                    "Int32" => 32,
                    "UInt32" => 32 | UNSIGNED,
                    "Int64" => 64,
                    "UInt64" => 64 | UNSIGNED,
                    "Single" => 32 | FLOAT,
                    "Double" => 64 | FLOAT,
                    _ => return Ok(false),
                };
                self.byte_list(a0, b);
                let t = self.tmp(3);
                self.copy(t, a0);
                if rest.is_empty() { self.constant(t + 1, Const::Nil); } else { self.copy(t + 1, a0 + 1); }
                self.constant(t + 2, Const::Int(kind));
                self.library(a0, I::NumberFromBytes, [t, t + 1, t + 2]);
            }
            ("System.BitConverter", "ToString", [b, rest @ ..]) if is_bytes(b) => {
                self.byte_list(a0, b);
                let t = self.tmp(4);
                self.copy(t, a0);
                self.constant(t + 1, Const::Int(DASHED));
                match rest.len() {
                    0 => {}
                    1 => {
                        self.copy(t + 2, a0 + 1);
                        let (len, c) = (self.tmp(1), self.tmp(1));
                        self.emit(Op::Length { dst: len, src: a0 });
                        self.binary(c, Arith::Sub, len, a0 + 1);
                        self.copy(t + 3, c);
                    }
                    _ => {
                        self.copy(t + 2, a0 + 1);
                        self.copy(t + 3, a0 + 2);
                    }
                }
                self.library(a0, I::BytesToText, run(t, if rest.is_empty() { 2 } else { 4 }));
            }
            ("System.Convert", "ToBase64String" | "ToHexString" | "ToHexStringLower", [b, ..]) if is_bytes(b) => {
                self.byte_list(a0, b);
                let format = match name { "ToBase64String" => BASE64, "ToHexString" => BASE16, _ => 3 };
                self.number_call(a0, I::BytesToText, &[a0], format);
            }
            ("System.Convert", "FromBase64String" | "FromHexString", ["string"]) => {
                let format = if name == "FromBase64String" { BASE64 } else { BASE16 };
                self.number_call(a0, I::BytesFromText, &[a0], format);
            }
            ("System.Buffers.Binary.BinaryPrimitives", "ReverseEndianness", [p]) if param_kind(p).is_some() => {
                let kind = param_kind(p).unwrap_or(32);
                self.number_call(a0, I::ReverseBytes, &[a0], kind);
            }
            ("System.Buffers.Binary.BinaryPrimitives", op, [s, ..]) if is_span(s) && (op.starts_with("Read") || op.starts_with("Write")) => {
                let big = op.ends_with("BigEndian");
                if !big && !op.ends_with("LittleEndian") { return Ok(false); }
                let stem = op.trim_start_matches("Read").trim_start_matches("Write").trim_end_matches("BigEndian").trim_end_matches("LittleEndian");
                let Some(kind) = type_kind(stem) else { return Ok(false) };
                let kind = if big { kind | BIG } else { kind };
                if op.starts_with("Read") {
                    self.byte_list(a0, s);
                    let t = self.tmp(3);
                    self.copy(t, a0);
                    self.constant(t + 1, Const::Nil);
                    self.constant(t + 2, Const::Int(kind));
                    self.library(a0, I::NumberFromBytes, [t, t + 1, t + 2]);
                } else {
                    let bytes = self.tmp(1);
                    self.number_call(bytes, I::NumberToBytes, &[a0 + 1], kind);
                    self.write_bytes(a0, bytes);
                }
            }
            ("System.Globalization.CultureInfo" | "System.Globalization.NumberFormatInfo" | "System.Globalization.CompareInfo", g, _) if g.starts_with("get_") && g != "get_Name" && g != "get_DisplayName" => self.int32(a0, 0),
            ("System.Globalization.CultureInfo", ".ctor", _) => self.int32(a0, 0),
            ("System.Globalization.CultureInfo", "GetCultureInfo" | "CreateSpecificCulture", _) => self.int32(a0, 0),
            ("System.Globalization.CultureInfo", s, _) if s.starts_with("set_") => {}
            ("System.Globalization.CultureInfo", "get_Name" | "get_DisplayName" | "ToString", _) if fw.has_this => self.constant(a0, Const::text("")),
            ("System.StringComparer", g, []) if comparison_number(g).is_some() => self.int32(a0, comparison_number(g).unwrap_or(4)),
            ("System.StringComparer", "Compare", ["string", "string"]) => {
                let (culture, ignore, r) = (self.tmp(1), self.tmp(1), self.tmp(1));
                self.comparer_flags(a0, ignore, culture);
                self.compare_texts(r, a0 + 1, a0 + 2, ignore, culture);
                self.copy(a0, r);
            }
            ("System.StringComparer", "Equals", ["string", "string"]) => {
                let (culture, ignore, r) = (self.tmp(1), self.tmp(1), self.tmp(1));
                self.comparer_flags(a0, ignore, culture);
                self.compare_texts(r, a0 + 1, a0 + 2, ignore, culture);
                let zero = self.tmp(1);
                self.int32(zero, 0);
                self.compare(a0, Compare::Eq, r, zero);
                self.convert(a0, a0, abi::INT32, Narrow::Wrap);
            }
            ("System.StringComparer", "GetHashCode", ["string"]) => {
                let t = self.tmp(1);
                self.copy(t, a0 + 1);
                self.fold_when(t, t, a0);
                self.library(a0, I::Hash, [t]);
                self.convert(a0, a0, abi::INT32, Narrow::Wrap);
            }
            ("System.String", "ToUpper" | "ToLower", [c]) if c.ends_with("CultureInfo") => {
                self.library(a0, if name == "ToUpper" { I::TextUpper } else { I::TextLower }, [a0]);
            }
            ("System.String", "ReplaceLineEndings", rest) if rest.len() <= 1 => {
                let t = self.tmp(3);
                self.copy(t, a0);
                self.constant(t + 1, Const::text("\r\n"));
                self.constant(t + 2, Const::text("\n"));
                self.library(a0, I::TextReplace, [t, t + 1, t + 2]);
                self.copy(t, a0);
                self.constant(t + 1, Const::text("\r"));
                self.library(a0, I::TextReplace, [t, t + 1, t + 2]);
                if rest.len() == 1 {
                    self.copy(t, a0);
                    self.constant(t + 1, Const::text("\n"));
                    self.copy(t + 2, a0 + 1);
                    self.library(a0, I::TextReplace, [t, t + 1, t + 2]);
                }
            }
            ("System.String", "Format", [prov, "string", ..]) if prov.ends_with("IFormatProvider") => {
                if let Some(t) = self.lit(a0 + 1) { self.lits.insert(a0, t); }
                for i in 0..n - 1 { self.copy(a0 + i, a0 + i + 1); }
                let array = ps.len() == 3 && ps[2].ends_with("[]");
                if self.format_template(a0, n - 1, array)? { return Ok(true); }
                if array { return self.format_array(a0); }
                self.library(a0, I::TextFormatBraces, run(a0, n - 1));
            }
            ("System.Enum", "ToString", ["string"]) => {
                let Some(t) = self.cur_enum else { return self.enum_format_by_class(a0).map(|()| true) };
                let key = self.g.enum_to_string(t)?;
                let kind = super::numbers::rep_kind(self.rep_of_type(t)?).unwrap_or(32);
                let (named, end, k, c) = (self.label(), self.label(), self.tmp(1), self.tmp(1));
                self.branch_nil(a0 + 1, true, named);
                for general in ["G", "g", "F", "f"] {
                    self.constant(k, Const::text(general));
                    self.compare(c, Compare::Eq, a0 + 1, k);
                    self.branch(c, true, named);
                }
                let digits = match self.rep_of_type(t)? {
                    Rep::I1 | Rep::U1 => 2,
                    Rep::I2 | Rep::U2 | Rep::Char => 4,
                    Rep::I8 | Rep::U8 => 16,
                    _ => 8,
                };
                for hex in ["X", "x"] {
                    let skip = self.label();
                    self.constant(k, Const::text(hex));
                    self.compare(c, Compare::Eq, a0 + 1, k);
                    self.branch(c, false, skip);
                    self.constant(a0 + 1, Const::text(&format!("{hex}{digits}")));
                    self.bind(skip);
                }
                self.format_number(a0, a0, a0 + 1, (kind & !FLOAT) | ENUM);
                self.jump(end);
                self.bind(named);
                self.call_key(key, &[a0], Some(a0));
                self.bind(end);
            }
            ("System.IO.StringReader", ".ctor", ["string"]) => {
                let p = self.tmp(2);
                self.copy(p, a0);
                self.int32(p + 1, 0);
                self.emit(Op::New { dst: a0, kind: abi::LIST, items: vec![p, p + 1] });
            }
            ("System.IO.StringReader" | "System.IO.TextReader", m, _) if fw.has_this => return self.reader_member(m, a0),
            ("System.Runtime.InteropServices.MemoryMarshal", "AsBytes" | "Cast", _) => {
                return Err(format!("MemoryMarshal.{name}: reinterpreting elements as bytes"));
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// The flags of the `StringComparison` the comparer in `R(comparer)` stands for.
    pub(super) fn comparer_flags(&mut self, comparer: usize, ignore: usize, culture: usize) {
        let (c, k) = (self.tmp(1), self.tmp(1));
        self.convert(c, comparer, abi::INT32, Narrow::Wrap);
        self.copy(ignore, c);
        self.int32(k, 4);
        self.compare(culture, Compare::Lt, c, k);
    }

    fn reader_member(&mut self, member: &str, a0: usize) -> Result<bool, String> {
        if !matches!(member, "ReadToEnd" | "ReadLine" | "Read" | "Peek" | "Dispose" | "Close") { return Ok(false); }
        if matches!(member, "Dispose" | "Close") { return Ok(true); }
        let (rd, k0, k1, txt, pos, len, c, p) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(3));
        let (more, end) = (self.label(), self.label());
        self.copy(rd, a0);
        self.int32(k0, 0);
        self.int32(k1, 1);
        self.emit(Op::GetIndex { dst: txt, on: rd, key: k0 });
        self.emit(Op::GetIndex { dst: pos, on: rd, key: k1 });
        self.library(len, I::Length, [txt]);
        self.convert(len, len, abi::INT32, Narrow::Wrap);
        self.compare(c, Compare::Ge, pos, len);
        self.branch(c, false, more);
        match member {
            "ReadToEnd" => self.constant(a0, Const::text("")),
            "ReadLine" => self.constant(a0, Const::Nil),
            _ => self.int32(a0, -1),
        }
        self.jump(end);
        self.bind(more);
        self.copy(p, txt);
        self.copy(p + 1, pos);
        match member {
            "ReadToEnd" => {
                self.library(a0, I::TextSubstring, [p, p + 1]);
                self.emit(Op::SetIndex { on: rd, key: k1, src: len });
            }
            "ReadLine" => {
                let (stop, next, zero, found, cut) = (self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
                self.constant(p + 1, Const::text("\n"));
                self.copy(p + 2, pos);
                self.library(stop, I::TextFind, [p, p + 1, p + 2]);
                self.convert(stop, stop, abi::INT32, Narrow::Wrap);
                self.int32(zero, 0);
                self.compare(c, Compare::Ge, stop, zero);
                self.branch(c, true, found);
                self.copy(stop, len);
                self.copy(next, len);
                self.jump(cut);
                self.bind(found);
                self.binary(next, Arith::Add, stop, Const::Int32(1));
                self.bind(cut);
                self.copy(p + 1, pos);
                self.binary(p + 2, Arith::Sub, stop, pos);
                self.library(a0, I::TextSubstring, [p, p + 1, p + 2]);
                self.emit(Op::SetIndex { on: rd, key: k1, src: next });
                let (plain, tail) = (self.label(), self.tmp(2));
                self.copy(tail, a0);
                self.constant(tail + 1, Const::text("\r"));
                self.library(c, I::TextEndsWith, [tail, tail + 1]);
                self.branch(c, false, plain);
                self.copy(p, a0);
                self.int32(p + 1, 0);
                self.library(len, I::Length, [a0]);
                self.convert(len, len, abi::INT32, Narrow::Wrap);
                self.binary(p + 2, Arith::Sub, len, Const::Int32(1));
                self.library(a0, I::TextSubstring, [p, p + 1, p + 2]);
                self.bind(plain);
            }
            _ => {
                self.library(a0, I::TextUnitAt, [p, p + 1]);
                self.convert(a0, a0, abi::INT32, Narrow::Wrap);
                if member == "Read" {
                    let next = self.tmp(1);
                    self.binary(next, Arith::Add, pos, Const::Int32(1));
                    self.emit(Op::SetIndex { on: rd, key: k1, src: next });
                }
            }
        }
        self.bind(end);
        Ok(true)
    }
}
