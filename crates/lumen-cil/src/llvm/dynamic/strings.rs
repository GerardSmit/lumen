//! `System.String` members the text module does not cover: concatenation and joins over arrays and
//! spans, `StringComparison` overloads, white space tests and the constructors over spans and slices.
use super::calls::Fw;
use super::span::is_span;
use super::tx::Tx;
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::Intrinsic as I;
use lumen_vm::ir::{Args, Arith, Compare, Const, FuncId, Label, Narrow, Op};

const ORDINAL: i32 = 4;

fn is_comparison(p: &str) -> bool {
    p.ends_with("StringComparison")
}

fn is_list_of_text(p: &str) -> bool {
    p == "string[]" || p == "object[]" || p == "System.ReadOnlySpan`1<string>" || p == "System.ReadOnlySpan`1<object>"
}

impl<'g, 'r> Tx<'g, 'r> {
    /// `R(dst)` = the elements of the list `R(list)` as one text, `null` elements being empty.
    fn concat_list(&mut self, dst: usize, list: usize) {
        let (len, i, c, v, piece, top, end, skip) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label(), self.label());
        self.emit(Op::Length { dst: len, src: list });
        self.convert(len, len, abi::INT32, Narrow::Wrap);
        self.constant(dst, Const::text(""));
        self.int32(i, 0);
        self.bind(top);
        self.compare(c, Compare::Lt, i, len);
        self.branch(c, false, end);
        self.emit(Op::GetIndex { dst: v, on: list, key: i });
        self.branch_nil(v, true, skip);
        self.copy(piece, v);
        self.library(piece, I::ToText, [piece]);
        self.concat_onto(dst, piece);
        self.bind(skip);
        self.binary(i, Arith::Add, i, Const::Int32(1));
        self.jump(top);
        self.bind(end);
    }

    /// `R(dst)` = `R(dst)` followed by `R(piece)`, for registers that are not a run.
    pub(super) fn concat_onto(&mut self, dst: usize, piece: usize) {
        let pair = self.tmp(2);
        self.copy(pair, dst);
        self.copy(pair + 1, piece);
        self.emit(Op::Concat { dst, parts: vec![pair, pair + 1] });
    }

    /// `R(list)` as a list: a span becomes a copy of its elements.
    fn as_list(&mut self, list: usize, param: &str) {
        if is_span(super::tx::open_name(param)) {
            let t = self.tmp(1);
            self.span_to_list(t, list);
            self.copy(list, t);
        }
    }

    /// The text of `R(reg)` for a concatenation argument of the given parameter type.
    fn concat_piece(&mut self, reg: usize, param: &str) {
        match param {
            "char" => self.char_text(reg),
            "System.ReadOnlySpan`1<char>" => {
                let t = self.tmp(1);
                self.span_to_text(t, reg);
                self.copy(reg, t);
            }
            "object" => {
                let (empty, end) = (self.label(), self.label());
                self.branch_nil(reg, true, empty);
                self.library(reg, I::ToText, [reg]);
                self.jump(end);
                self.bind(empty);
                self.constant(reg, Const::text(""));
                self.bind(end);
            }
            _ => {}
        }
    }

    /// `R(a)` and `R(b)` lower-cased when the flag in `R(flag)` has its low bit set.
    pub(super) fn fold_when(&mut self, a: usize, b: usize, flag: usize) {
        let (t, skip) = (self.tmp(1), self.label());
        self.convert(t, flag, abi::INT32, Narrow::Wrap);
        self.binary(t, Arith::And, t, Const::Int32(1));
        self.branch(t, false, skip);
        self.library(a, I::TextLower, [a]);
        self.library(b, I::TextLower, [b]);
        self.bind(skip);
    }

    /// `R(dst)` = -1, 0 or 1 comparing `R(x)` with `R(y)`. A culture comparison orders by the letters
    /// first and puts lower case before upper case among equal letters.
    /// `R(dst)` = the order of two texts, either of which may be null (and sorts first).
    pub(super) fn compare_texts(&mut self, dst: usize, x: usize, y: usize, ignore: usize, culture: usize) {
        let (x_nil, y_nil, both, end) = (self.label(), self.label(), self.label(), self.label());
        self.branch_nil(x, true, x_nil);
        self.branch_nil(y, true, y_nil);
        self.compare_present(dst, x, y, ignore, culture);
        self.jump(end);
        self.bind(x_nil);
        self.branch_nil(y, true, both);
        self.int32(dst, -1);
        self.jump(end);
        self.bind(both);
        self.int32(dst, 0);
        self.jump(end);
        self.bind(y_nil);
        self.int32(dst, 1);
        self.bind(end);
    }

    fn compare_present(&mut self, dst: usize, x: usize, y: usize, ignore: usize, culture: usize) {
        let (lx, ly, ign, done, ordinal, plain, c, zero, r) = (self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label(), self.label(), self.tmp(1), self.tmp(1), self.tmp(2));
        self.int32(zero, 0);
        self.convert(ign, ignore, abi::INT32, Narrow::Wrap);
        self.binary(ign, Arith::And, ign, Const::Int32(1));
        self.copy(lx, x);
        self.copy(ly, y);
        self.library(lx, I::TextLower, [lx]);
        self.library(ly, I::TextLower, [ly]);
        self.branch(culture, false, ordinal);
        self.copy(r, lx);
        self.copy(r + 1, ly);
        self.library(dst, I::TextCompare, [r, r + 1]);
        self.convert(dst, dst, abi::INT32, Narrow::Wrap);
        self.branch(ign, true, done);
        self.compare(c, Compare::Ne, dst, zero);
        self.branch(c, true, done);
        self.copy(r, x);
        self.copy(r + 1, y);
        self.library(dst, I::TextCompare, [r, r + 1]);
        self.convert(dst, dst, abi::INT32, Narrow::Wrap);
        self.binary(dst, Arith::Sub, zero, dst);
        self.jump(done);
        self.bind(ordinal);
        self.branch(ign, true, plain);
        self.copy(r, x);
        self.copy(r + 1, y);
        self.library(dst, I::TextCompare, [r, r + 1]);
        self.convert(dst, dst, abi::INT32, Narrow::Wrap);
        self.jump(done);
        self.bind(plain);
        self.copy(r, lx);
        self.copy(r + 1, ly);
        self.library(dst, I::TextCompare, [r, r + 1]);
        self.convert(dst, dst, abi::INT32, Narrow::Wrap);
        self.bind(done);
        self.convert(dst, dst, abi::INT32, Narrow::Wrap);
    }

    /// Culture and ignore-case flags of a `StringComparison` value in `R(cmp)`.
    fn comparison_flags(&mut self, cmp: usize) -> (usize, usize) {
        let (culture, k) = (self.tmp(1), self.tmp(1));
        self.int32(k, ORDINAL);
        self.convert(culture, cmp, abi::INT32, Narrow::Wrap);
        self.compare(culture, Compare::Lt, culture, k);
        (culture, cmp)
    }

    pub(super) fn strings_framework(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let (owner, name) = (fw.owner.as_str(), fw.name.as_str());
        if owner != "System.String" { return Ok(false); }
        let ps: Vec<&str> = fw.params.iter().map(String::as_str).collect();
        match (name, ps.as_slice()) {
            ("Concat", [p]) if is_list_of_text(p) => {
                self.as_list(a0, p);
                let out = self.tmp(1);
                self.concat_list(out, a0);
                self.copy(a0, out);
            }
            ("Concat", [p]) if *p == "object" => self.concat_piece(a0, "object"),
            ("Concat", ps) if (2..=4).contains(&ps.len()) && ps.iter().all(|p| matches!(*p, "string" | "char" | "object" | "System.ReadOnlySpan`1<char>")) => {
                for (i, p) in ps.iter().enumerate() { self.concat_piece(a0 + i, p); }
                self.emit(Op::Concat { dst: a0, parts: (a0..=a0 + n - 1).collect() });
            }
            ("Join", [s, items]) if (*s == "string" || *s == "char") && (is_list_of_text(items) || items.starts_with("System.Collections.Generic.IEnumerable")) => {
                if *s == "char" { self.char_text(a0); }
                let t = self.tmp(2);
                self.as_list(a0 + 1, items);
                self.enumeration_order(a0 + 1);
                if let Some(&e) = fw.targs.first() {
                    if self.g.rt.ts.ty(e).kind == crate::types::TypeKind::Enum {
                        let (key, f, p) = (self.g.enum_to_string(e)?, self.tmp(1), self.tmp(2));
                        self.closure(f, key);
                        self.copy(p, a0 + 1);
                        self.copy(p + 1, f);
                        self.library(a0 + 1, I::ListMap, [p, p + 1]);
                    } else if self.rep_of_type(e)? == super::tx::Rep::Char {
                        let key = self.g.synth("$char_text", 1, |tx| { tx.char_text(0); tx.emit(Op::Return { values: Args::one(0) }); Ok(()) })?;
                        let (f, p) = (self.tmp(1), self.tmp(2));
                        self.closure(f, key);
                        self.copy(p, a0 + 1);
                        self.copy(p + 1, f);
                        self.library(a0 + 1, I::ListMap, [p, p + 1]);
                    }
                }
                self.copy(t, a0);
                self.copy(t + 1, a0 + 1);
                self.library(a0, I::TextJoin, [t, t + 1]);
            }
            ("Join", [s, "string[]", "i4", "i4"]) if *s == "string" || *s == "char" => {
                if *s == "char" { self.char_text(a0); }
                let (total, zero, part, t) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(2));
                self.int32(zero, 0);
                self.emit(Op::Length { dst: total, src: a0 + 1 });
                self.convert(total, total, abi::INT32, Narrow::Wrap);
                self.span_check(a0 + 2, a0 + 3, total);
                self.emit(Op::NewFilled { dst: part, count: a0 + 3, fill: Const::Nil });
                self.move_run(part, zero, a0 + 1, a0 + 2, a0 + 3);
                self.copy(t, a0);
                self.copy(t + 1, part);
                self.library(a0, I::TextJoin, [t, t + 1]);
            }
            ("IsNullOrWhiteSpace", ["string"]) => {
                let (yes, end, zero, len) = (self.label(), self.label(), self.tmp(1), self.tmp(1));
                self.branch_nil(a0, true, yes);
                self.library(a0, I::TextTrim, [a0]);
                self.library(len, I::Length, [a0]);
                self.int32(zero, 0);
                self.compare(a0, Compare::Eq, len, zero);
                self.convert(a0, a0, abi::INT32, Narrow::Wrap);
                self.jump(end);
                self.bind(yes);
                self.int32(a0, 1);
                self.bind(end);
            }
            ("Equals", ["string", "string", c]) if is_comparison(c) => {
                let (ignore, r) = (a0 + 2, self.tmp(1));
                self.fold_when(a0, a0 + 1, ignore);
                self.compare(r, Compare::Eq, a0, a0 + 1);
                self.convert(a0, r, abi::INT32, Narrow::Wrap);
            }
            ("Equals", ["string", c]) if is_comparison(c) && fw.has_this => {
                let r = self.tmp(1);
                self.fold_when(a0, a0 + 1, a0 + 2);
                self.compare(r, Compare::Eq, a0, a0 + 1);
                self.convert(a0, r, abi::INT32, Narrow::Wrap);
            }
            ("Compare", ["string", "string", c]) if is_comparison(c) => {
                let (culture, ignore) = self.comparison_flags(a0 + 2);
                let r = self.tmp(1);
                self.compare_texts(r, a0, a0 + 1, ignore, culture);
                self.copy(a0, r);
            }
            ("Compare", ["string", "string", "bool"]) => {
                let (culture, r) = (self.tmp(1), self.tmp(1));
                self.constant(culture, Const::Bool(true));
                self.compare_texts(r, a0, a0 + 1, a0 + 2, culture);
                self.copy(a0, r);
            }
            ("Compare", ["string", "string"]) | ("CompareTo", ["string"]) => {
                let (culture, ignore, r) = (self.tmp(1), self.tmp(1), self.tmp(1));
                self.constant(culture, Const::Bool(true));
                self.int32(ignore, 0);
                self.compare_texts(r, a0, a0 + 1, ignore, culture);
                self.copy(a0, r);
            }
            ("StartsWith" | "EndsWith" | "Contains" | "IndexOf" | "LastIndexOf", ["string", c]) if is_comparison(c) => {
                self.fold_when(a0, a0 + 1, a0 + 2);
                let id = match name {
                    "StartsWith" => I::TextStartsWith,
                    "EndsWith" => I::TextEndsWith,
                    "Contains" => I::TextContains,
                    "IndexOf" => I::TextFind,
                    _ => I::TextFindLast,
                };
                self.library(a0, id, [a0, a0 + 1]);
                if let Some(r) = fw.ret { self.normalize(a0, r); }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// `new string(...)` over a slice of an array or a span of characters.
    pub(super) fn string_ctor(&mut self, fw: &Fw, a0: usize) -> Result<bool, String> {
        match fw.params.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
            ["char[]", "i4", "i4"] => {
                let (total, zero, part, t) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                self.null_check(a0);
                self.int32(zero, 0);
                self.emit(Op::Length { dst: total, src: a0 });
                self.convert(total, total, abi::INT32, Narrow::Wrap);
                self.span_check(a0 + 1, a0 + 2, total);
                self.emit(Op::NewFilled { dst: part, count: a0 + 2, fill: Const::Nil });
                self.move_run(part, zero, a0, a0 + 1, a0 + 2);
                self.array_to_text(t, part);
                self.copy(a0, t);
            }
            ["System.ReadOnlySpan`1<char>"] => {
                let t = self.tmp(1);
                self.span_to_text(t, a0);
                self.copy(a0, t);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

impl<'r> super::Gen<'r> {
    /// The functions `(comparer, text)`, `(comparer, a, b)` and `(comparer, a, b)` that hash, test and order
    /// texts for a `StringComparer`, which is held as the `StringComparison` number it stands for.
    fn string_comparer_callables(&mut self) -> Result<(FuncId, FuncId, FuncId), String> {
        let hash = self.synth("$stringcomparer.hash", 2, |tx| {
            let (t, r) = (tx.tmp(1), tx.tmp(1));
            tx.copy(t, 1);
            tx.fold_when(t, t, 0);
            tx.library(r, I::Hash, [t]);
            tx.emit(Op::Return { values: Args::one(r) });
            Ok(())
        })?;
        let equals = self.synth("$stringcomparer.equals", 3, |tx| {
            let (culture, ignore, r, zero, c) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.comparer_flags(0, ignore, culture);
            tx.compare_texts(r, 1, 2, ignore, culture);
            tx.int32(zero, 0);
            tx.compare(c, Compare::Eq, r, zero);
            tx.convert(c, c, abi::INT32, Narrow::Wrap);
            tx.emit(Op::Return { values: Args::one(c) });
            Ok(())
        })?;
        let compare = self.synth("$stringcomparer.compare", 3, |tx| {
            let (culture, ignore, r) = (tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.comparer_flags(0, ignore, culture);
            tx.compare_texts(r, 1, 2, ignore, culture);
            tx.emit(Op::Return { values: Args::one(r) });
            Ok(())
        })?;
        Ok((hash, equals, compare))
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    fn is_string_comparer(&mut self, comparer: usize, otherwise: Label) {
        let (tg, k, c) = (self.tmp(1), self.tmp(1), self.tmp(1));
        self.library(tg, I::TagOf, [comparer]);
        self.constant(k, Const::Int(i64::from(abi::INT32)));
        self.compare(c, Compare::Eq, tg, k);
        self.branch(c, false, otherwise);
    }

    /// `R(dst)` = the `[hash, equal]` callables of a `StringComparer` in `R(comparer)`; other values continue.
    pub(super) fn string_comparer_keying(&mut self, dst: usize, comparer: usize, end: Label) -> Result<(), String> {
        let (hash, equals, _) = self.g.string_comparer_callables()?;
        let (other, p, q, h, e) = (self.label(), self.tmp(2), self.tmp(2), self.tmp(1), self.tmp(1));
        self.is_string_comparer(comparer, other);
        self.closure(p, hash);
        self.copy(p + 1, comparer);
        self.library(h, I::Bind, [p, p + 1]);
        self.closure(q, equals);
        self.copy(q + 1, comparer);
        self.library(e, I::Bind, [q, q + 1]);
        self.list_of(dst, &[h, e]);
        self.jump(end);
        self.bind(other);
        Ok(())
    }

    /// `R(dst)` = the comparison function of a `StringComparer` in `R(comparer)`; other values continue.
    pub(super) fn string_comparer_function(&mut self, dst: usize, comparer: usize, end: Label) -> Result<(), String> {
        let (_, _, compare) = self.g.string_comparer_callables()?;
        let (other, p) = (self.label(), self.tmp(2));
        self.is_string_comparer(comparer, other);
        self.closure(p, compare);
        self.copy(p + 1, comparer);
        self.library(dst, I::Bind, [p, p + 1]);
        self.jump(end);
        self.bind(other);
        Ok(())
    }
}
