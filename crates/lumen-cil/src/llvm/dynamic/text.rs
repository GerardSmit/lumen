//! Boxing, type and enum names, number format strings, `StringBuilder`,
//! interpolation and the string and character members.
use super::calls::Fw;
use super::tx::{Rep, Tx};
use super::{Gen, NAME_FIELD, TOSTRING_HOOK};
use crate::types::{MethodId, TypeId};
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::Intrinsic as I;
use lumen_vm::ir::{run, Args, Arith, Compare, Const, FuncId, Label, Narrow, Op, Results};
use std::rc::Rc;

const STATE: &str = "s";
const BOXED: &str = "v";

/// The class of string builders and interpolation handlers.
pub(super) const BUILDER_CLASS: &str = "System.Text.StringBuilder";

impl<'g, 'r> Tx<'g, 'r> {
    pub fn install(&mut self, cls: usize, methods: &[(String, FuncId)], natives: &[(String, I)]) {
        for (slot, key) in methods {
            let f = self.tmp(1);
            self.emit(Op::Closure { dst: f, function: *key, captures: vec![] });
            self.set_field(cls, slot, f);
        }
        for (slot, id) in natives {
            let f = self.tmp(1);
            self.constant(f, Const::Native(*id));
            self.set_field(cls, slot, f);
        }
    }

    pub fn name_class(&mut self, cls: usize, name: &str) {
        let n = self.tmp(1);
        self.constant(n, Const::text(&super::tx::display_type(name)));
        self.set_field(cls, NAME_FIELD, n);
    }

    /// Names the array in `R(arr)` after its element type.
    pub fn name_array(&mut self, arr: usize, elem: TypeId) {
        let name = Self::array_name(&self.g.rt.ts.ty(elem).name);
        self.name_table(arr, Const::text(&name));
    }

    pub fn array_name(elem: &str) -> String { format!("{}[]", super::tx::display_type(elem)) }

    pub fn name_table(&mut self, table: usize, name: Const) {
        let p = self.tmp(2);
        self.copy(p, table);
        self.constant(p + 1, name);
        self.library(p, I::SetClassName, [p, p + 1]);
    }

    /// The class name of an object.
    pub fn type_name(&mut self, dst: usize, src: usize) {
        let p = self.tmp(3);
        self.copy(p, src);
        self.constant(p + 1, Const::text(NAME_FIELD));
        self.constant(p + 2, Const::text("System.Object"));
        self.library(dst, I::GetAttribute, [p, p + 1, p + 2]);
    }

    /// The name of the .NET type of any value.
    pub fn get_type_name(&mut self, dst: usize, src: usize) {
        let (tag, k, f, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.label());
        self.library(tag, I::TagOf, [src]);
        let kinds: [(u32, &str); 9] = [
            (abi::INT32, "System.Int32"),
            (abi::INT, "System.Int64"),
            (abi::NUM, "System.Double"),
            (abi::FLOAT32, "System.Single"),
            (abi::BOOL, "System.Boolean"),
            (abi::REF + 1 + u32::from(abi::ON_TEXT), "System.String"),
            (abi::REF + 1 + u32::from(abi::ON_LIST), "System.Object[]"),
            (abi::REF + 1 + u32::from(abi::ON_MAP), "System.Collections.Generic.Dictionary`2"),
            (abi::REF + 1 + u32::from(abi::ON_SET), "System.Collections.Generic.HashSet`1"),
        ];
        for (value, name) in kinds {
            let next = self.label();
            self.int32(k, value as i32);
            self.compare(f, Compare::Eq, tag, k);
            self.branch(f, false, next);
            if value == abi::REF + 1 + u32::from(abi::ON_LIST) {
                self.library(dst, I::ClassName, [src]);
                self.branch_nil(dst, false, end);
            }
            self.constant(dst, Const::text(name));
            self.jump(end);
            self.bind(next);
        }
        self.delegate_type_name(dst, src, end);
        self.type_name(dst, src);
        self.bind(end);
    }

    /// Ends at `end` with `R(dst)` the name of the delegate type of a function value in `R(src)`; falls through otherwise.
    fn delegate_type_name(&mut self, dst: usize, src: usize, end: Label) {
        let (tag, k, f, p, next) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(3), self.label());
        self.g.delegates = true;
        self.library(tag, I::TagOf, [src]);
        self.int32(k, (abi::REF + 1 + u32::from(abi::ON_FUNCTION)) as i32);
        self.compare(f, Compare::Eq, tag, k);
        self.branch(f, false, next);
        self.get_global(p, super::tx::DELEGATES_GLOBAL);
        self.copy(p + 1, src);
        self.library(p + 1, I::FunctionName, [p + 1]);
        self.constant(p + 2, Const::Nil);
        self.library(dst, I::MapGet, [p, p + 1, p + 2]);
        self.branch_nil(dst, false, end);
        self.constant(dst, Const::text("System.Delegate"));
        self.jump(end);
        self.bind(next);
    }

    pub fn box_wrapped(&mut self, dst: usize, src: usize, t: TypeId) {
        let (c, v) = (self.tmp(1), self.tmp(1));
        self.copy(v, src);
        self.class_of(c, t);
        self.emit(Op::NewObject { dst, kind: abi::OBJECT, proto: c });
        self.set_field(dst, BOXED, v);
    }

    /// `R(dst)` = the number of the enum in `R(src)`, which is the number itself or a boxed wrapper of it.
    pub fn enum_scalar(&mut self, dst: usize, src: usize) {
        let (p, inner, plain, end) = (self.tmp(2), self.tmp(1), self.label(), self.label());
        self.copy(p, src);
        self.constant(p + 1, Const::text(BOXED));
        self.library(inner, I::TagOf, [src]);
        self.int32(p + 1, 16);
        self.compare(inner, Compare::Lt, inner, p + 1);
        self.branch(inner, true, plain);
        self.constant(p + 1, Const::text(BOXED));
        self.library(dst, I::RawGet, [p, p + 1]);
        self.jump(end);
        self.bind(plain);
        self.copy(dst, src);
        self.bind(end);
    }

    pub fn unbox_wrapped(&mut self, dst: usize, src: usize) {
        self.null_check(src);
        self.get_field(dst, src, BOXED);
    }

    /// `R(dst)` = decimal text of the 64-bit integer in `R(src)` read as unsigned.
    pub fn u64_text(&mut self, dst: usize, src: usize) {
        let (zero, c, qr, p, plain, end) = (self.tmp(1), self.tmp(1), self.tmp(2), self.tmp(2), self.label(), self.label());
        self.constant(zero, Const::Int(0));
        self.compare(c, Compare::Lt, src, zero);
        self.branch(c, false, plain);
        self.copy(p, src);
        self.constant(p + 1, Const::Int(10));
        self.library(qr, I::UnsignedDivide, [p, p + 1]);
        self.library(qr + 1, I::UnsignedRemainder, [p, p + 1]);
        self.library(qr, I::ToText, [qr]);
        self.library(qr + 1, I::ToText, [qr + 1]);
        self.emit(Op::Concat { dst, parts: vec![qr, qr + 1] });
        self.jump(end);
        self.bind(plain);
        self.copy(dst, src);
        self.library(dst, I::ToText, [dst]);
        self.bind(end);
    }

    /// `R(dst)` = text of the value in `R(src)` of the given type, `null` being empty.
    pub fn display_of(&mut self, dst: usize, src: usize, t: TypeId) -> Result<(), String> {
        let tname = self.g.rt.ts.ty(t).name.to_string();
        if self.wide_text(dst, src, &tname, None) { return Ok(()); }
        let rep = self.rep_of_type(t)?;
        let kind = self.g.rt.ts.ty(t).kind;
        if kind == crate::types::TypeKind::Enum {
            let key = self.g.enum_to_string(t)?;
            self.call_key(key, &[src], Some(dst));
            return Ok(());
        }
        match rep {
            Rep::Char => { self.copy(dst, src); self.library(dst, I::TextFromUnits, [dst]); }
            Rep::Bool => { self.copy(dst, src); self.bool_text(dst)?; }
            Rep::U4 => { self.convert(dst, src, abi::INT, Narrow::Wrap); self.binary(dst, Arith::And, dst, Const::Int(0xffff_ffff)); self.library(dst, I::ToText, [dst]); }
            Rep::U8 => self.u64_text(dst, src),
            Rep::I1 | Rep::U1 | Rep::I2 | Rep::U2 | Rep::I4 | Rep::I8 | Rep::N | Rep::R4 | Rep::R8 => { self.copy(dst, src); self.library(dst, I::ToText, [dst]); }
            _ => {
                let (empty, end) = (self.label(), self.label());
                self.branch_nil(src, true, empty);
                self.copy(dst, src);
                if &*self.g.rt.ts.ty(t).name != "System.String" { self.library(dst, I::ToText, [dst]); }
                self.jump(end);
                self.bind(empty);
                self.constant(dst, Const::text(""));
                self.bind(end);
            }
        }
        Ok(())
    }

    /// The text of a value with an optional format and alignment, as an interpolation hole shows it.
    fn display_formatted(&mut self, dst: usize, src: usize, t: TypeId, format: Option<&str>, align: Option<usize>) -> Result<(), String> {
        let kind = super::numbers::rep_kind(self.rep_of_type(t)?).filter(|_| self.g.rt.ts.ty(t).kind != crate::types::TypeKind::Enum);
        let tname = self.g.rt.ts.ty(t).name.to_string();
        let spec = self.tmp(1);
        if let Some(f) = format { self.constant(spec, Const::text(f)); }
        let formatted = match (format, kind) {
            (Some(_), None) => self.g.formattable_key(t)?,
            _ => None,
        };
        match (format, kind) {
            _ if formatted.is_some() => {
                let (w, nil) = (self.tmp(3), self.tmp(1));
                self.constant(nil, Const::Nil);
                self.copy(w, src);
                self.copy(w + 1, spec);
                self.copy(w + 2, nil);
                if let Some(key) = formatted { self.call_key(key, &[w, w + 1, w + 2], Some(dst)); }
            }
            _ if self.wide_text(dst, src, &tname, format.map(|_| spec)) => {}
            (Some(f), Some(kind)) => {
                let spec = self.tmp(1);
                self.constant(spec, Const::text(f));
                self.format_number(dst, src, spec, kind);
            }
            _ => self.display_of(dst, src, t)?,
        }
        if let Some(a) = align {
            let (zero, c, neg, p, end, done) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(2), self.label(), self.label());
            self.int32(zero, 0);
            self.compare(c, Compare::Gt, a, zero);
            let right = self.label();
            self.branch(c, true, right);
            self.compare(c, Compare::Lt, a, zero);
            self.branch(c, false, done);
            self.binary(neg, Arith::Sub, zero, a);
            self.copy(p, dst);
            self.copy(p + 1, neg);
            self.library(dst, I::TextPadEnd, [p, p + 1]);
            self.jump(end);
            self.bind(right);
            self.copy(p, dst);
            self.copy(p + 1, a);
            self.library(dst, I::TextPadStart, [p, p + 1]);
            self.bind(done);
            self.bind(end);
        }
        Ok(())
    }

    pub(super) fn lit(&self, reg: usize) -> Option<Rc<str>> { self.lits.get(&reg).cloned() }

    fn state_of(&mut self, dst: usize, handle: usize) {
        let k = self.tmp(1);
        self.constant(k, Const::text(STATE));
        self.emit(Op::GetIndex { dst, on: handle, key: k });
    }

    fn set_state(&mut self, handle: usize, value: usize) {
        let k = self.tmp(1);
        self.constant(k, Const::text(STATE));
        self.emit(Op::SetIndex { on: handle, key: k, src: value });
    }

    fn append_text(&mut self, handle: usize, piece: usize) {
        let w = self.tmp(2);
        self.state_of(w, handle);
        self.copy(w + 1, piece);
        self.emit(Op::Concat { dst: w, parts: vec![w, w + 1] });
        self.set_state(handle, w);
    }

    /// What a builder shows where only `Object.ToString` is known.
    pub(super) fn builder_text(&mut self) { self.state_of(0, 0); }

    fn new_state(&mut self, dst: usize, initial: Option<usize>) {
        let (m, s) = (self.tmp(1), self.tmp(1));
        match initial {
            Some(i) => self.copy(s, i),
            None => self.constant(s, Const::text("")),
        }
        self.g.builders = true;
        self.get_global(m, BUILDER_CLASS);
        self.emit(Op::NewObject { dst: m, kind: abi::MAP, proto: m });
        self.set_state(m, s);
        self.copy(dst, m);
    }

    /// Text for appending a value of a parameter type to a builder, in `R(dst)`.
    fn text_of_param(&mut self, dst: usize, src: usize, param: &str) -> Result<(), String> {
        self.copy(dst, src);
        match param {
            "string" | "object" => {
                let (empty, end) = (self.label(), self.label());
                self.branch_nil(src, true, empty);
                if param == "object" { self.library(dst, I::ToText, [dst]); }
                self.jump(end);
                self.bind(empty);
                self.constant(dst, Const::text(""));
                self.bind(end);
            }
            "char" => self.library(dst, I::TextFromUnits, [dst]),
            "bool" => { self.bool_text(dst)?; }
            "i4" | "i8" | "i2" | "i1" | "u1" | "u2" | "r4" | "r8" => self.library(dst, I::ToText, [dst]),
            "u4" => { self.convert(dst, src, abi::INT, Narrow::Wrap); self.binary(dst, Arith::And, dst, Const::Int(0xffff_ffff)); self.library(dst, I::ToText, [dst]); }
            "u8" => self.u64_text(dst, src),
            "char[]" => {
                let (empty, end) = (self.label(), self.label());
                self.branch_nil(src, true, empty);
                self.array_to_text(dst, src);
                self.jump(end);
                self.bind(empty);
                self.constant(dst, Const::text(""));
                self.bind(end);
            }
            "System.ReadOnlySpan`1<char>" => self.span_to_text(dst, src),
            other => return Err(format!("text of a {other} argument")),
        }
        Ok(())
    }

    pub fn new_builder(&mut self, fw: &Fw, a0: usize) -> Result<(), String> {
        match fw.params.first().map(String::as_str) {
            Some("string") => {
                let (empty, end, t) = (self.label(), self.label(), self.tmp(1));
                self.branch_nil(a0, true, empty);
                self.new_state(t, Some(a0));
                self.jump(end);
                self.bind(empty);
                self.new_state(t, None);
                self.bind(end);
                self.copy(a0, t);
            }
            _ => self.new_state(a0, None),
        }
        Ok(())
    }

    fn string_builder_member(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let ps: Vec<&str> = fw.params.iter().map(String::as_str).collect();
        let t = self.tmp(2);
        match (fw.name.as_str(), ps.as_slice()) {
            ("Append", [p]) => {
                self.text_of_param(t, a0 + 1, p)?;
                self.append_text(a0, t);
            }
            ("Append", ["char", "i4"]) => {
                self.library(t, I::TextFromUnits, [a0 + 1]);
                self.copy(t + 1, a0 + 2);
                self.library(t, I::TextRepeat, [t, t + 1]);
                self.append_text(a0, t);
            }
            ("AppendLine", []) => {
                self.constant(t, Const::text("\n"));
                self.append_text(a0, t);
            }
            ("AppendLine", [p]) => {
                self.text_of_param(t, a0 + 1, p)?;
                self.constant(t + 1, Const::text("\n"));
                self.emit(Op::Concat { dst: t, parts: vec![t, t + 1] });
                self.append_text(a0, t);
            }
            ("ToString", []) => self.state_of(a0, a0),
            ("ToString", ["i4", "i4"]) => {
                self.state_of(t, a0);
                let p = self.tmp(3);
                self.copy(p, t);
                self.copy(p + 1, a0 + 1);
                self.copy(p + 2, a0 + 2);
                self.library(a0, I::TextSubstring, [p, p + 1, p + 2]);
            }
            ("get_Length", []) => {
                self.state_of(t, a0);
                self.library(t, I::Length, [t]);
                self.convert(a0, t, abi::INT32, Narrow::Wrap);
            }
            ("get_Chars", [_]) => {
                let p = self.tmp(2);
                self.state_of(p, a0);
                self.copy(p + 1, a0 + 1);
                self.library(a0, I::TextUnitAt, [p, p + 1]);
                self.convert(a0, a0, abi::INT32, Narrow::Wrap);
            }
            ("set_Length", ["i4"]) => {
                let (cur, len, c, shorter, end, q, pad) = (self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label(), self.tmp(3), self.tmp(1));
                self.state_of(cur, a0);
                self.library(len, I::Length, [cur]);
                self.convert(len, len, abi::INT32, Narrow::Wrap);
                self.compare(c, Compare::Lt, a0 + 1, len);
                self.branch(c, true, shorter);
                self.binary(len, Arith::Sub, a0 + 1, len);
                self.constant(q, Const::text("\0"));
                self.copy(q + 1, len);
                self.library(pad, I::TextRepeat, [q, q + 1]);
                self.emit(Op::Concat { dst: cur, parts: (cur..=pad).collect() });
                self.jump(end);
                self.bind(shorter);
                self.copy(q, cur);
                self.int32(q + 1, 0);
                self.copy(q + 2, a0 + 1);
                self.library(cur, I::TextSubstring, [q, q + 1, q + 2]);
                self.bind(end);
                self.set_state(a0, cur);
            }
            ("set_Chars", ["i4", "char"]) => {
                let q = self.tmp(3);
                self.state_of(q, a0);
                self.copy(q + 1, a0 + 1);
                self.int32(q + 2, 1);
                self.library(t, I::TextRemove, [q, q + 1, q + 2]);
                self.state_of(q, a0);
                self.copy(q, t);
                self.copy(q + 1, a0 + 1);
                self.library(q + 2, I::TextFromUnits, [a0 + 2]);
                self.library(t, I::TextInsert, [q, q + 1, q + 2]);
                self.set_state(a0, t);
            }
            ("Clear", []) => {
                self.constant(t, Const::text(""));
                self.set_state(a0, t);
            }
            ("Insert", ["i4", p]) => {
                let q = self.tmp(3);
                self.state_of(q, a0);
                self.copy(q + 1, a0 + 1);
                self.text_of_param(q + 2, a0 + 2, p)?;
                self.library(t, I::TextInsert, [q, q + 1, q + 2]);
                self.set_state(a0, t);
            }
            ("Remove", ["i4", "i4"]) => {
                let q = self.tmp(3);
                self.state_of(q, a0);
                self.copy(q + 1, a0 + 1);
                self.copy(q + 2, a0 + 2);
                self.library(t, I::TextRemove, [q, q + 1, q + 2]);
                self.set_state(a0, t);
            }
            ("Replace", ["string", "string"]) => {
                let q = self.tmp(3);
                self.state_of(q, a0);
                self.copy(q + 1, a0 + 1);
                self.copy(q + 2, a0 + 2);
                self.library(t, I::TextReplace, [q, q + 1, q + 2]);
                self.set_state(a0, t);
            }
            _ => { let _ = n; return Ok(false) }
        }
        Ok(true)
    }

    fn handler_member(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let ps: Vec<&str> = fw.params.iter().map(String::as_str).collect();
        match (fw.name.as_str(), ps.as_slice()) {
            (".ctor", _) => {
                let s = self.tmp(1);
                self.new_state(s, None);
                self.store_through(a0, s);
            }
            ("AppendLiteral", ["string"]) => {
                let h = self.tmp(1);
                self.deref(h, a0);
                self.append_text(h, a0 + 1);
            }
            ("AppendFormatted", _) => {
                let t = match fw.targs.last().copied() {
                    Some(t) => t,
                    None => self.g.rt.ts.known_type("System.String")?,
                };
                let generic = !fw.targs.is_empty();
                let value_type = if generic { t } else if ps.first() == Some(&"object") { self.g.rt.ts.known_type("System.Object")? } else { self.g.rt.ts.known_type("System.String")? };
                let (mut format, mut align): (Option<Rc<str>>, Option<usize>) = (None, None);
                for (i, p) in ps.iter().enumerate().skip(1) {
                    match *p {
                        "string" => format = self.lit(a0 + 1 + i),
                        "i4" => align = Some(a0 + 1 + i),
                        _ => {}
                    }
                }
                let (h, piece) = (self.tmp(1), self.tmp(1));
                self.deref(h, a0);
                self.display_formatted(piece, a0 + 1, value_type, format.as_deref(), align)?;
                self.append_text(h, piece);
            }
            ("ToStringAndClear" | "ToString", []) => {
                let h = self.tmp(1);
                self.deref(h, a0);
                self.state_of(a0, h);
            }
            _ => { let _ = n; return Ok(false) }
        }
        Ok(true)
    }

    pub fn array_to_text(&mut self, dst: usize, array: usize) {
        let (len, i, c, piece, top, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(2), self.label(), self.label());
        self.emit(Op::Length { dst: len, src: array });
        self.constant(dst, Const::text(""));
        self.int32(i, 0);
        self.bind(top);
        self.compare(c, Compare::Lt, i, len);
        self.branch(c, false, end);
        self.emit(Op::GetIndex { dst: piece, on: array, key: i });
        self.library(piece, I::TextFromUnits, [piece]);
        self.copy(piece + 1, dst);
        self.emit(Op::Concat { dst, parts: (piece + 1..=piece).collect() });
        self.binary(i, Arith::Add, i, Const::Int32(1));
        self.jump(top);
        self.bind(end);
    }

    pub(super) fn text_to_array(&mut self, dst: usize, s: usize) {
        let (len, i, c, v, top, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(2), self.label(), self.label());
        self.emit(Op::Length { dst: len, src: s });
        self.convert(len, len, abi::INT32, Narrow::Wrap);
        self.emit(Op::NewFilled { dst, count: len, fill: Const::Int32(0) });
        self.int32(i, 0);
        self.bind(top);
        self.compare(c, Compare::Lt, i, len);
        self.branch(c, false, end);
        self.copy(v, s);
        self.copy(v + 1, i);
        self.library(v, I::TextUnitAt, [v, v + 1]);
        self.convert(v, v, abi::INT32, Narrow::Wrap);
        self.emit(Op::SetIndex { on: dst, key: i, src: v });
        self.binary(i, Arith::Add, i, Const::Int32(1));
        self.jump(top);
        self.bind(end);
    }

    /// Splits with a set of separator characters given as an array, optionally dropping empty entries.
    fn split_chars(&mut self, a0: usize, remove_empty: Option<usize>) -> Result<(), String> {
        let (first, i, len, c, sep, ch, v, top, end, many) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(2), self.label(), self.label(), self.label());
        let s = self.tmp(1);
        self.copy(s, a0);
        self.emit(Op::Length { dst: len, src: a0 + 1 });
        self.int32(i, 0);
        self.compare(c, Compare::Eq, len, i);
        self.branch(c, false, many);
        self.copy(v, s);
        self.library(s, I::TextSplitWhitespace, [v]);
        self.jump(end);
        self.bind(many);
        self.emit(Op::GetIndex { dst: first, on: a0 + 1, key: i });
        self.library(first, I::TextFromUnits, [first]);
        self.int32(i, 1);
        self.bind(top);
        self.compare(c, Compare::Lt, i, len);
        let done = self.label();
        self.branch(c, false, done);
        self.emit(Op::GetIndex { dst: ch, on: a0 + 1, key: i });
        self.library(sep, I::TextFromUnits, [ch]);
        let q = self.tmp(3);
        self.copy(q, s);
        self.copy(q + 1, sep);
        self.copy(q + 2, first);
        self.library(s, I::TextReplace, [q, q + 1, q + 2]);
        self.binary(i, Arith::Add, i, Const::Int32(1));
        self.jump(top);
        self.bind(done);
        let p = self.tmp(2);
        self.copy(p, s);
        self.copy(p + 1, first);
        self.library(s, I::TextSplit, [p, p + 1]);
        self.bind(end);
        if let Some(opt) = remove_empty { self.drop_empty(s, opt)?; }
        self.copy(a0, s);
        Ok(())
    }

    /// Filters the empty strings from the list in `R(list)` when the options value in `R(options)` asks for it.
    fn drop_empty(&mut self, list: usize, options: usize) -> Result<(), String> {
        let (plain, c, z, p) = (self.label(), self.tmp(1), self.tmp(1), self.tmp(2));
        self.int32(z, 2);
        self.binary(c, Arith::And, options, z);
        self.int32(z, 0);
        self.compare(c, Compare::Eq, c, z);
        self.branch(c, true, plain);
        let trim = self.g.synth("$text.trim", 1, |tx| {
            let r = tx.tmp(1);
            tx.library(r, I::TextTrim, [0]);
            tx.emit(Op::Return { values: Args::one(r) });
            Ok(())
        })?;
        self.emit(Op::Closure { dst: p + 1, function: trim, captures: vec![] });
        self.copy(p, list);
        self.library(list, I::ListMap, [p, p + 1]);
        self.bind(plain);
        let (keep, c, z, p) = (self.label(), self.tmp(1), self.tmp(1), self.tmp(2));
        self.int32(z, 1);
        self.binary(c, Arith::And, options, z);
        self.int32(z, 0);
        self.compare(c, Compare::Eq, c, z);
        self.branch(c, true, keep);
        let key = self.g.synth("$text.nonEmpty", 1, |tx| {
            let r = tx.tmp(1);
            tx.emit(Op::Length { dst: r, src: 0 });
            tx.emit(Op::Return { values: Args::one(r) });
            Ok(())
        })?;
        self.emit(Op::Closure { dst: p, function: key, captures: vec![] });
        self.copy(p + 1, list);
        self.library(p, I::Filter, [p, p + 1]);
        self.library(list, I::ListFrom, [p]);
        self.bind(keep);
        Ok(())
    }

    /// `R(an)` and `R(bn)` = 1 when the number in `R(a)` or `R(b)` is NaN, else 0.
    fn nan_flags(&mut self, an: usize, bn: usize, a: usize, b: usize) {
        self.compare(an, Compare::Ne, a, a);
        self.convert(an, an, abi::INT32, Narrow::Wrap);
        self.compare(bn, Compare::Ne, b, b);
        self.convert(bn, bn, abi::INT32, Narrow::Wrap);
    }

    fn char_class(&mut self, a0: usize, id: I) {
        self.library(a0, I::TextFromUnits, [a0]);
        self.library(a0, id, [a0]);
        self.convert(a0, a0, abi::INT32, Narrow::Wrap);
    }

    pub fn text_framework(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let (owner, name) = (fw.owner.as_str(), fw.name.as_str());
        let ps: Vec<&str> = fw.params.iter().map(String::as_str).collect();
        let normalized = |tx: &mut Self, id: I, count: usize| {
            tx.library(a0, id, run(a0, count));
            if let Some(r) = fw.ret { tx.normalize(a0, r); }
        };
        match (owner, name, ps.as_slice()) {
            ("System.Text.StringBuilder", _, _) => return self.string_builder_member(fw, a0, n),
            (o, _, _) if o.ends_with("DefaultInterpolatedStringHandler") => return self.handler_member(fw, a0, n),

            ("System.Nullable`1", ".ctor", [_]) => self.store_through(a0, a0 + 1),
            ("System.Nullable`1", "get_HasValue", []) => {
                self.deref(a0, a0);
                let (no, end) = (self.label(), self.label());
                self.branch_nil(a0, true, no);
                self.int32(a0, 1);
                self.jump(end);
                self.bind(no);
                self.int32(a0, 0);
                self.bind(end);
            }
            ("System.Nullable`1", "ToString", []) => {
                let inner = fw.owner_type.and_then(|t| self.g.rt.ts.ty(t).generic_args.first().copied()).ok_or("Nullable without an argument")?;
                let (none, end) = (self.label(), self.label());
                self.deref(a0, a0);
                self.branch_nil(a0, true, none);
                self.display_of(a0, a0, inner)?;
                self.jump(end);
                self.bind(none);
                self.constant(a0, Const::text(""));
                self.bind(end);
            }
            ("System.Nullable`1", "GetHashCode", []) => {
                let (none, end) = (self.label(), self.label());
                self.deref(a0, a0);
                self.branch_nil(a0, true, none);
                self.library(a0, I::KeyHash, [a0]);
                self.convert(a0, a0, abi::INT32, Narrow::Wrap);
                self.jump(end);
                self.bind(none);
                self.int32(a0, 0);
                self.bind(end);
            }
            ("System.Nullable`1", "Equals", [_]) => {
                let (none, end, other_nil) = (self.label(), self.label(), self.label());
                self.deref(a0, a0);
                self.branch_nil(a0, true, none);
                self.branch_nil(a0 + 1, true, other_nil);
                self.compare(a0, Compare::Eq, a0, a0 + 1);
                self.convert(a0, a0, abi::INT32, Narrow::Wrap);
                self.jump(end);
                self.bind(other_nil);
                self.int32(a0, 0);
                self.jump(end);
                self.bind(none);
                self.compare(a0, Compare::Eq, a0 + 1, a0);
                self.convert(a0, a0, abi::INT32, Narrow::Wrap);
                self.bind(end);
            }
            ("System.Nullable`1", "get_Value", []) => {
                self.deref(a0, a0);
                let ok = self.label();
                self.branch_nil(a0, false, ok);
                self.throw_new("System.InvalidOperationException", "Nullable object must have a value.");
                self.bind(ok);
            }
            ("System.Nullable`1", "GetValueOrDefault", []) => {
                self.deref(a0, a0);
                let ok = self.label();
                self.branch_nil(a0, false, ok);
                let inner = fw.targs.first().copied().ok_or("Nullable without an argument")?;
                let rep = self.rep_of_type(inner)?;
                self.default(a0, rep)?;
                self.bind(ok);
            }
            ("System.Nullable`1", "GetValueOrDefault", [_]) => {
                self.deref(a0, a0);
                let ok = self.label();
                self.branch_nil(a0, false, ok);
                self.copy(a0, a0 + 1);
                self.bind(ok);
            }

            ("System.Object", "GetType", []) | ("System.Type", "GetTypeFromHandle", [_]) => {
                if name == "GetType" {
                    match self.cur_enum {
                        Some(t) => { let n = super::tx::display_type(&self.g.rt.ts.ty(t).name); self.constant(a0, Const::text(&n)); }
                        None => self.get_type_name(a0, a0),
                    }
                }
            }
            ("System.Type" | "System.Reflection.MemberInfo" | "System.Reflection.TypeInfo" | "System.Reflection.MethodInfo" | "System.Reflection.MethodBase" | "System.Reflection.FieldInfo" | "System.Reflection.RtFieldInfo", "get_Name", []) => {
                let (member, fin) = (self.tmp(1), self.label());
                let (tag, k) = (self.tmp(1), self.tmp(1));
                self.library(tag, I::TagOf, [a0]);
                self.int32(k, (abi::REF + 1 + u32::from(abi::ON_LIST)) as i32);
                self.compare(member, Compare::Eq, tag, k);
                let plain_type = self.label();
                self.branch(member, false, plain_type);
                self.element(a0, a0, 0);
                self.jump(fin);
                self.bind(plain_type);
                let (p, done) = (self.tmp(2), self.label());
                {
                    let (q, tick, open, none) = (self.tmp(3), self.tmp(1), self.tmp(1), self.label());
                    let absent = self.tmp(1);
                    self.int32(absent, -1);
                    for (needle, at) in [("`", tick), ("[", open)] {
                        self.copy(q, a0);
                        self.constant(q + 1, Const::text(needle));
                        self.library(at, I::TextFind, [q, q + 1]);
                        let eq = self.tmp(1);
                        self.compare(eq, Compare::Eq, at, absent);
                        self.branch(eq, true, none);
                    }
                    let lt = self.tmp(1);
                    self.compare(lt, Compare::Lt, tick, open);
                    self.branch(lt, false, none);
                    self.copy(q, a0);
                    self.int32(q + 1, 0);
                    self.copy(q + 2, open);
                    self.library(a0, I::TextSlice, [q, q + 1, q + 2]);
                    self.bind(none);
                }
                for (sep, width) in [("::", 2), (".", 1), ("+", 1)] {
                    let (c, none) = (self.tmp(1), self.label());
                    self.copy(p, a0);
                    self.constant(p + 1, Const::text(sep));
                    self.library(c, I::TextFindLast, [p, p + 1]);
                    self.int32(p + 1, -1);
                    let eq = self.tmp(1);
                    self.compare(eq, Compare::Eq, c, p + 1);
                    self.branch(eq, true, none);
                    self.binary(c, Arith::Add, c, Const::Int32(width));
                    self.copy(p, a0);
                    self.copy(p + 1, c);
                    self.library(a0, I::TextSubstring, [p, p + 1]);
                    if width == 2 { self.jump(done); }
                    self.bind(none);
                }
                self.bind(done);
                self.bind(fin);
            }
            ("System.Type" | "System.Reflection.TypeInfo", "get_FullName" | "ToString", []) => {}
            ("System.Type", "op_Equality" | "Equals", _) => { self.compare(a0, Compare::Eq, a0, a0 + 1); self.convert(a0, a0, abi::INT32, Narrow::Wrap); }
            ("System.Type", "op_Inequality", _) => { self.compare(a0, Compare::Ne, a0, a0 + 1); self.convert(a0, a0, abi::INT32, Narrow::Wrap); }

            ("System.Enum", "ToString", []) => {
                match self.cur_enum {
                    Some(t) => {
                        let key = self.g.enum_to_string(t)?;
                        self.call_key(key, &[a0], Some(a0));
                    }
                    None => self.library(a0, I::ToText, [a0]),
                }
            }
            ("System.Enum", "HasFlag", [_]) => {
                let (v, m) = (self.tmp(1), self.tmp(1));
                self.enum_scalar(v, a0);
                self.enum_scalar(m, a0 + 1);
                self.convert(v, v, abi::INT, Narrow::Wrap);
                self.convert(m, m, abi::INT, Narrow::Wrap);
                self.binary(v, Arith::And, v, m);
                self.compare(a0, Compare::Eq, v, m);
                self.convert(a0, a0, abi::INT32, Narrow::Wrap);
            }

            ("System.Char", "ToString", []) => self.library(a0, I::TextFromUnits, [a0]),
            ("System.Char", "IsDigit", [_]) => self.char_class(a0, I::TextIsDigit),
            ("System.Char", "IsLetter", [_]) => self.char_class(a0, I::TextIsAlpha),
            ("System.Char", "IsWhiteSpace", [_]) => self.char_class(a0, I::TextIsSpace),
            ("System.Char", "IsUpper", [_]) => self.char_class(a0, I::TextIsUpper),
            ("System.Char", "IsLower", [_]) => self.char_class(a0, I::TextIsLower),
            ("System.Char", "IsLetterOrDigit", [_]) => {
                let (t, r) = (self.tmp(1), self.tmp(1));
                self.library(t, I::TextFromUnits, [a0]);
                self.library(r, I::TextIsDigit, [t]);
                self.library(a0, I::TextIsAlpha, [t]);
                self.convert(a0, a0, abi::INT32, Narrow::Wrap);
                self.convert(r, r, abi::INT32, Narrow::Wrap);
                self.binary(a0, Arith::Or, a0, r);
                self.convert(a0, a0, abi::INT32, Narrow::Wrap);
            }
            ("System.Char", "ToUpper" | "ToUpperInvariant" | "ToLower" | "ToLowerInvariant", [_]) => {
                let up = name.starts_with("ToUpper");
                self.library(a0, I::TextFromUnits, [a0]);
                self.library(a0, if up { I::TextUpper } else { I::TextLower }, [a0]);
                self.int32(a0 + 1, 0);
                self.library(a0, I::TextUnitAt, [a0, a0 + 1]);
                self.convert(a0, a0, abi::INT32, Narrow::Wrap);
            }

            ("System.String", "get_Empty", []) => self.constant(a0, Const::text("")),
            ("System.String", "Split", ["System.ReadOnlySpan`1<char>" | "System.Span`1<char>", rest @ ..]) if rest.len() <= 1 => {
                let list = self.tmp(1);
                self.span_to_list(list, a0 + 1);
                self.copy(a0 + 1, list);
                self.split_chars(a0, if rest.is_empty() { None } else { Some(a0 + 2) })?;
            }
            ("System.String", "Split", ["char[]"]) => { self.split_chars(a0, None)?; }
            ("System.String", "Split", ["char[]", _]) => { self.split_chars(a0, Some(a0 + 2))?; }
            ("System.String", "Split", ["char" | "string", "i4", _]) => {
                if fw.params[0] == "char" { self.library(a0 + 1, I::TextFromUnits, [a0 + 1]); }
                let (o, p) = (a0 + 3, self.tmp(3));
                self.copy(p, a0);
                self.copy(p + 1, a0 + 1);
                self.copy(p + 2, a0 + 2);
                self.library(a0, I::TextSplit, [p, p + 1, p + 2]);
                self.drop_empty(a0, o)?;
            }
            ("System.String", "Split", ["char", _]) => {
                self.library(a0 + 1, I::TextFromUnits, [a0 + 1]);
                let o = a0 + 2;
                self.library(a0, I::TextSplit, [a0, a0 + 1]);
                self.drop_empty(a0, o)?;
            }
            ("System.String", "Split", ["string", _]) => {
                let o = a0 + 2;
                self.library(a0, I::TextSplit, [a0, a0 + 1]);
                self.drop_empty(a0, o)?;
            }
            ("System.String", "Split", ["string"]) => self.library(a0, I::TextSplit, [a0, a0 + 1]),
            ("System.String", "ToCharArray", []) => { let t = self.tmp(1); self.copy(t, a0); self.text_to_array(a0, t); }
            ("System.String", "Contains", ["char"]) => { self.library(a0 + 1, I::TextFromUnits, [a0 + 1]); normalized(self, I::TextContains, 2); }
            ("System.String", "StartsWith", ["char"]) => { self.library(a0 + 1, I::TextFromUnits, [a0 + 1]); normalized(self, I::TextStartsWith, 2); }
            ("System.String", "EndsWith", ["char"]) => { self.library(a0 + 1, I::TextFromUnits, [a0 + 1]); normalized(self, I::TextEndsWith, 2); }
            ("System.String", "LastIndexOf", ["string"]) => normalized(self, I::TextFindLast, 2),
            ("System.String", "LastIndexOf", ["char"]) => { self.library(a0 + 1, I::TextFromUnits, [a0 + 1]); normalized(self, I::TextFindLast, 2); }
            ("System.String", "IndexOf", ["string", "i4"]) => normalized(self, I::TextFind, 3),
            ("System.String", "IndexOf", ["char", "i4"]) => { self.library(a0 + 1, I::TextFromUnits, [a0 + 1]); normalized(self, I::TextFind, 3); }
            ("System.String", "Insert", ["i4", "string"]) => {
                let p = self.tmp(3);
                self.copy(p, a0);
                self.copy(p + 1, a0 + 1);
                self.copy(p + 2, a0 + 2);
                self.library(a0, I::TextInsert, [p, p + 1, p + 2]);
            }
            ("System.String", "Remove", ["i4"]) => {
                self.copy(a0 + 2, a0 + 1);
                self.int32(a0 + 2, i32::MAX);
                self.library(a0, I::TextRemove, [a0, a0 + 1, a0 + 2]);
            }
            ("System.String", "Remove", ["i4", "i4"]) => self.library(a0, I::TextRemove, [a0, a0 + 1, a0 + 2]),
            ("System.String", "PadLeft", ["i4", "char"]) => { self.library(a0 + 2, I::TextFromUnits, [a0 + 2]); self.library(a0, I::TextPadStart, [a0, a0 + 1, a0 + 2]); }
            ("System.String", "PadRight", ["i4", "char"]) => { self.library(a0 + 2, I::TextFromUnits, [a0 + 2]); self.library(a0, I::TextPadEnd, [a0, a0 + 1, a0 + 2]); }
            ("System.String", "Trim", ["char"]) => { self.library(a0 + 1, I::TextFromUnits, [a0 + 1]); self.library(a0, I::TextTrim, [a0, a0 + 1]); }
            ("System.String", "TrimStart", ["char"]) => { self.library(a0 + 1, I::TextFromUnits, [a0 + 1]); self.library(a0, I::TextTrimStart, [a0, a0 + 1]); }
            ("System.String", "TrimEnd", ["char"]) => { self.library(a0 + 1, I::TextFromUnits, [a0 + 1]); self.library(a0, I::TextTrimEnd, [a0, a0 + 1]); }
            ("System.String", "CompareOrdinal", ["string", "string"]) => normalized(self, I::UnitsDifference, 2),
            ("System.String", "Format", [t, ..]) if *t == "string" => {
                let array = ps.get(1).is_some_and(|p| p.ends_with("[]")) && ps.len() == 2;
                if self.format_template(a0, n, array)? { return Ok(true); }
                if array {
                    return self.format_array(a0);
                }
                self.library(a0, I::TextFormatBraces, run(a0, n));
            }

            ("System.Double" | "System.Single", "Equals", ["r8" | "r4"]) if fw.has_this => {
                let (e, an, bn) = (self.tmp(1), self.tmp(1), self.tmp(1));
                self.nan_flags(an, bn, a0, a0 + 1);
                self.compare(e, Compare::Eq, a0, a0 + 1);
                self.convert(e, e, abi::INT32, Narrow::Wrap);
                self.binary(an, Arith::And, an, bn);
                self.binary(a0, Arith::Or, e, an);
            }
            ("System.Double" | "System.Single", "CompareTo", ["r8" | "r4"]) => {
                let (g, l, an, bn) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                self.nan_flags(an, bn, a0, a0 + 1);
                self.compare(g, Compare::Gt, a0, a0 + 1);
                self.convert(g, g, abi::INT32, Narrow::Wrap);
                self.compare(l, Compare::Lt, a0, a0 + 1);
                self.convert(l, l, abi::INT32, Narrow::Wrap);
                self.binary(g, Arith::Sub, g, l);
                let k = self.tmp(1);
                self.binary(k, Arith::Sub, bn, an);
                self.binary(a0, Arith::Add, g, k);
            }
            ("System.Int32" | "System.Int64" | "System.Double" | "System.Single" | "System.Char" | "System.Boolean", "Equals", [_]) if fw.has_this => {
                self.compare(a0, Compare::Eq, a0, a0 + 1);
                self.convert(a0, a0, abi::INT32, Narrow::Wrap);
            }
            ("System.Int32" | "System.Int64" | "System.Double" | "System.Single" | "System.Char", "GetHashCode", []) => self.library(a0, I::Hash, [a0]),
            ("System.Int32" | "System.Int64" | "System.Double" | "System.Single" | "System.Char", "CompareTo", [_]) => {
                let (g, l) = (self.tmp(1), self.tmp(1));
                self.compare(g, Compare::Gt, a0, a0 + 1);
                self.convert(g, g, abi::INT32, Narrow::Wrap);
                self.compare(l, Compare::Lt, a0, a0 + 1);
                self.convert(l, l, abi::INT32, Narrow::Wrap);
                self.binary(a0, Arith::Sub, g, l);
            }
            ("System.Convert", "ToInt32" | "ToInt64", [p]) => match *p {
                "string" => normalized(self, I::ParseInteger, 1),
                "r8" => { self.library(a0, I::RoundEven, [a0]); self.convert(a0, a0, if name == "ToInt32" { abi::INT32 } else { abi::INT }, Narrow::Check); }
                _ => self.convert(a0, a0, if name == "ToInt32" { abi::INT32 } else { abi::INT }, Narrow::Check),
            },
            ("System.Convert", "ToDouble", [p]) => match *p {
                "string" => normalized(self, I::ParseNumber, 1),
                _ => self.convert(a0, a0, abi::NUM, Narrow::Wrap),
            },
            ("System.Convert", "ToString", [p]) => {
                let t = self.tmp(1);
                self.copy(t, a0);
                self.text_of_param(a0, t, p)?;
            }
            ("System.Math" | "System.MathF", "Log", [_, _]) => normalized(self, I::Log, 2),
            ("System.Math" | "System.MathF", "Clamp", [_, _, _]) => normalized(self, I::Clamp, 3),
            ("System.Math" | "System.MathF", "Cbrt", [_]) => normalized(self, I::Cbrt, 1),
            ("System.Math" | "System.MathF", "Sinh", [_]) => normalized(self, I::Sinh, 1),
            ("System.Math" | "System.MathF", "Cosh", [_]) => normalized(self, I::Cosh, 1),
            ("System.Math" | "System.MathF", "Tanh", [_]) => normalized(self, I::Tanh, 1),
            ("System.Math" | "System.MathF", "Log2", [_]) => normalized(self, I::Log2, 1),
            ("System.Double" | "System.Single", "IsNaN", [_]) => normalized(self, I::IsNan, 1),
            ("System.Double" | "System.Single", "IsFinite", [_]) => normalized(self, I::IsFinite, 1),
            ("System.Environment", "get_NewLine", []) => self.constant(a0, Const::text("\n")),

            ("System.Array", "Empty", []) => self.emit(Op::New { dst: a0, kind: abi::LIST, items: vec![] }),
            ("System.Array", "Sort", [_]) => self.library(a0, I::ListSort, [a0]),
            ("System.Array", "Sort", [_, c]) if c.contains("Comparison") => self.library(a0, I::ListSort, [a0, a0 + 1]),
            ("System.Array", "Reverse", [_]) => self.library(a0, I::ListReverse, [a0]),
            ("System.Array", "Clone", []) | ("System.Array", "ToArray", []) => self.library(a0, I::ListCopy, [a0]),
            ("System.Array", "Fill", [_, _]) => self.library(a0, I::ListFill, [a0, a0 + 1]),
            ("System.Array", "get_Rank", []) => self.int32(a0, 2),
            ("System.Array", "GetLength", [_]) => self.md_length(a0, true),
            ("System.Array", "GetUpperBound", [_]) => {
                self.md_length(a0, true);
                self.binary(a0, Arith::Sub, a0, Const::Int32(1));
            }
            ("System.Array", "GetLowerBound", [_]) => self.int32(a0, 0),
            ("System.Array", "get_Length", []) => self.md_length(a0, false),
            ("System.Array", "Copy", [_, _, _]) => self.array_copy(a0),
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// `string.Format` with its arguments in an array: the template and the elements form one call.
    pub(super) fn format_array(&mut self, a0: usize) -> Result<bool, String> {
        let (head, pair, f, out) = (self.tmp(1), self.tmp(2), self.tmp(1), self.tmp(1));
        self.emit(Op::New { dst: head, kind: abi::LIST, items: vec![a0] });
        self.copy(pair, head);
        self.copy(pair + 1, a0 + 1);
        self.library(out, I::ListExtend, [pair, pair + 1]);
        self.constant(f, Const::Native(I::TextFormatBraces));
        self.emit(Op::CallList { dst: a0, callee: f, list: head, names: None });
        Ok(true)
    }

    /// `Array.Copy(source, destination, length)` element by element.
    fn array_copy(&mut self, a0: usize) {
        let (i, c, v, top, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
        self.int32(i, 0);
        self.bind(top);
        self.compare(c, Compare::Lt, i, a0 + 2);
        self.branch(c, false, end);
        self.emit(Op::GetIndex { dst: v, on: a0, key: i });
        self.emit(Op::SetIndex { on: a0 + 1, key: i, src: v });
        self.binary(i, Arith::Add, i, Const::Int32(1));
        self.jump(top);
        self.bind(end);
    }

    /// The length of dimension `R(a0 + 1)`, or the number of elements, of a nested-list array.
    fn md_length(&mut self, a0: usize, dimension: bool) {
        let (cur, i, c, total, len, top, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
        self.copy(cur, a0);
        self.int32(i, 0);
        self.int32(total, 1);
        self.bind(top);
        if dimension {
            self.compare(c, Compare::Lt, i, a0 + 1);
            self.branch(c, false, end);
            self.int32(len, 0);
            self.emit(Op::GetIndex { dst: cur, on: cur, key: len });
            self.binary(i, Arith::Add, i, Const::Int32(1));
            self.jump(top);
        } else {
            let zero = self.label();
            self.emit(Op::Length { dst: len, src: cur });
            self.convert(len, len, abi::INT32, Narrow::Wrap);
            self.binary(total, Arith::Mul, total, len);
            self.int32(i, 0);
            self.compare(c, Compare::Eq, len, i);
            self.branch(c, true, zero);
            self.emit(Op::GetIndex { dst: cur, on: cur, key: i });
            self.library(c, I::IsList, [cur]);
            self.branch(c, true, top);
            self.jump(end);
            self.bind(zero);
            self.int32(total, 0);
        }
        self.bind(end);
        if dimension {
            self.emit(Op::Length { dst: a0, src: cur });
            self.convert(a0, a0, abi::INT32, Narrow::Wrap);
        } else {
            self.copy(a0, total);
        }
    }
}

impl<'r> Gen<'r> {
    pub(super) fn object_default(&mut self, name: &str, nparams: usize) -> Result<Option<FuncId>, String> {
        Ok(Some(match (name, nparams) {
            ("ToString", 0) => self.synth("$object.ToString", 1, |tx| {
                let r = tx.tmp(1);
                tx.type_name(r, 0);
                tx.emit(Op::Return { values: Args::one(r) });
                Ok(())
            })?,
            ("CompareTo", 1) => self.synth("$enum.CompareTo", 2, |tx| {
                let (x, y, g, l) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
                tx.get_field(x, 0, BOXED);
                tx.get_field(y, 1, BOXED);
                tx.compare(g, Compare::Gt, x, y);
                tx.convert(g, g, abi::INT32, Narrow::Wrap);
                tx.compare(l, Compare::Lt, x, y);
                tx.convert(l, l, abi::INT32, Narrow::Wrap);
                tx.binary(g, Arith::Sub, g, l);
                tx.emit(Op::Return { values: Args::one(g) });
                Ok(())
            })?,
            ("GetHashCode", 0) => self.synth("$object.GetHashCode", 1, |tx| {
                let r = tx.tmp(1);
                tx.library(r, I::Hash, [0]);
                tx.convert(r, r, abi::INT32, Narrow::Wrap);
                tx.emit(Op::Return { values: Args::one(r) });
                Ok(())
            })?,
            ("Equals", 1) => self.synth("$object.Equals", 2, |tx| {
                let r = tx.tmp(1);
                tx.library(r, I::RawEqual, [0, 1]);
                tx.convert(r, r, abi::INT32, Narrow::Wrap);
                tx.emit(Op::Return { values: Args::one(r) });
                Ok(())
            })?,
            _ => return Ok(None),
        }))
    }

    pub(super) fn register_box(&mut self, t: TypeId, d: MethodId) -> Result<(), String> {
        let (owner, name, np) = {
            let md = self.rt.ts.method(d);
            (self.rt.ts.ty(md.owner).name.to_string(), md.name.to_string(), md.sig().params.len())
        };
        if owner != "System.Object" && !(owner == "System.Enum" && name == "CompareTo") { return Ok(()); }
        let key = match (name.as_str(), np) {
            ("CompareTo", 1) => match self.object_default("CompareTo", 1)? { Some(k) => k, None => return Ok(()) },
            ("ToString", 0) => self.box_to_string(t)?,
            ("GetHashCode", 0) if self.rt.ts.ty(t).kind == crate::types::TypeKind::Enum => self.synth("$enum.GetHashCode", 1, |tx| {
                let r = tx.tmp(1);
                tx.get_field(r, 0, BOXED);
                tx.convert(r, r, abi::INT32, Narrow::Wrap);
                tx.emit(Op::Return { values: Args::one(r) });
                Ok(())
            })?,
            ("GetHashCode", 0) => self.synth("$box.GetHashCode", 1, |tx| {
                let r = tx.tmp(1);
                tx.get_field(r, 0, BOXED);
                tx.library(r, I::Hash, [r]);
                tx.convert(r, r, abi::INT32, Narrow::Wrap);
                tx.emit(Op::Return { values: Args::one(r) });
                Ok(())
            })?,
            ("Equals", 1) => self.synth("$box.Equals", 2, |tx| {
                let (a, b, no, end) = (tx.tmp(1), tx.tmp(2), tx.label(), tx.label());
                tx.branch_nil(1, true, no);
                tx.get_field(a, 0, BOXED);
                tx.copy(b, 1);
                tx.constant(b + 1, Const::text(BOXED));
                tx.library(b, I::RawGet, [b, b + 1]);
                tx.compare(a, Compare::Eq, a, b);
                tx.convert(a, a, abi::INT32, Narrow::Wrap);
                tx.jump(end);
                tx.bind(no);
                tx.int32(a, 0);
                tx.bind(end);
                tx.emit(Op::Return { values: Args::one(a) });
                Ok(())
            })?,
            _ => return Ok(()),
        };
        let slot = self.slot(d);
        self.methods.entry(t).or_default().push((slot, key));
        if name == "ToString" { self.methods.entry(t).or_default().push((TOSTRING_HOOK.to_string(), key)); }
        Ok(())
    }

    fn box_to_string(&mut self, t: TypeId) -> Result<FuncId, String> {
        let name = format!("$box.ToString.{}", self.rt.ts.ty(t).name);
        let is_enum = self.rt.ts.ty(t).kind == crate::types::TypeKind::Enum;
        let enum_key = if is_enum { Some(self.enum_to_string(t)?) } else { None };
        let prim = self.rt.ts.prim_of_type(t);
        self.synth(&name, 1, |tx| {
            let (v, r) = (tx.tmp(1), tx.tmp(1));
            tx.get_field(v, 0, BOXED);
            match (enum_key, prim) {
                (Some(key), _) => tx.call_key(key, &[v], Some(r)),
                (None, Some(crate::types::Prim::Char)) => tx.library(r, I::TextFromUnits, [v]),
                (None, Some(crate::types::Prim::U4)) => {
                    tx.convert(r, v, abi::INT, Narrow::Wrap);
                    tx.binary(r, Arith::And, r, Const::Int(0xffff_ffff));
                    tx.library(r, I::ToText, [r]);
                }
                _ => tx.library(r, I::ToText, [v]),
            }
            tx.emit(Op::Return { values: Args::one(r) });
            Ok(())
        })
    }
    /// A function that runs the type's static constructor and reports a failure as a `TypeInitializationException`, which it keeps and throws again on every later attempt.
    pub(super) fn cctor_runner(&mut self, t: TypeId, cctor: MethodId) -> Result<FuncId, String> {
        let body = self.want(cctor)?;
        let name = self.rt.ts.ty(t).name.to_string();
        let flag = format!("{name}::$cctor");
        let failed = format!("{name}::$cctor.error");
        self.synth(&format!("$cctor.run.{name}"), 0, move |tx| {
            let (exc, pad, e, w, ran, off) = (tx.tmp(1), tx.label(), tx.tmp(1), tx.tmp(1), tx.label(), tx.tmp(1));
            tx.emit(Op::GetGlobal { dst: e, name: Const::text(&failed), optional: true });
            tx.branch_nil(e, true, ran);
            tx.constant(off, Const::Bool(false));
            tx.set_global(&flag, off);
            tx.emit(Op::Throw { value: e, keeps_frames: false });
            tx.bind(ran);
            tx.enter(pad, exc);
            tx.emit(Op::Closure { dst: w, function: body, captures: vec![] });
            tx.emit(Op::Call { callee: w, receiver: None, args: Args::none(), results: Results::NONE });
            tx.leave();
            tx.emit(Op::Return { values: Args::none() });
            tx.bind(pad);
            let (e, c, m) = (tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.get_global(c, "System.TypeInitializationException");
            tx.emit(Op::NewObject { dst: e, kind: abi::OBJECT, proto: c });
            tx.set_field(e, "inner", exc);
            tx.constant(m, Const::text(&name));
            tx.set_field(e, "typeName", m);
            tx.constant(m, Const::text(&format!("The type initializer for '{name}' threw an exception.")));
            tx.set_field(e, "message", m);
            tx.set_global(&failed, e);
            tx.constant(m, Const::Bool(false));
            tx.set_global(&flag, m);
            tx.emit(Op::Throw { value: e, keeps_frames: false });
            Ok(())
        })
    }

    /// The named constants of an enum with their values, in declaration order.
    pub(super) fn enum_members(&mut self, t: TypeId) -> Vec<(String, i64)> {
        let mut members = Vec::new();
        for f in self.rt.ts.ty(t).fields.clone() {
            let fd = self.rt.ts.field(f);
            if !fd.is_static() || !fd.is_literal() { continue; }
            let bits = self.rt.ts.universe.get(fd.asm).field_constant(fd.rid);
            if let Some(b) = bits { members.push((fd.name.to_string(), b as i64)); }
        }
        members
    }


    /// A function from an enum value to its name, or the names of its flags.
    pub(super) fn enum_to_string(&mut self, t: TypeId) -> Result<FuncId, String> {
        let name = format!("$enum.ToString.{}", self.rt.ts.ty(t).name);
        let flags = self.rt.ts.type_has_attribute(t, "System.FlagsAttribute");
        let members = self.enum_members(t);
        self.synth(&name, 1, move |tx| {
            let (v, r, k, c) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            let plain = tx.label();
            tx.library(k, I::TagOf, [0]);
            tx.int32(c, 16);
            tx.compare(c, Compare::Lt, k, c);
            tx.branch(c, true, plain);
            let (p, inner) = (tx.tmp(2), tx.tmp(1));
            tx.copy(p, 0);
            tx.constant(p + 1, Const::text(BOXED));
            tx.library(inner, I::RawGet, [p, p + 1]);
            tx.branch_nil(inner, true, plain);
            tx.copy(0, inner);
            tx.bind(plain);
            tx.convert(v, 0, abi::INT, Narrow::Wrap);
            if !flags {
                for (member, value) in &members {
                    let next = tx.label();
                    tx.constant(k, Const::Int(*value));
                    tx.compare(c, Compare::Eq, v, k);
                    tx.branch(c, false, next);
                    tx.constant(r, Const::text(member));
                    tx.emit(Op::Return { values: Args::one(r) });
                    tx.bind(next);
                }
                tx.library(r, I::ToText, [v]);
                tx.emit(Op::Return { values: Args::one(r) });
                return Ok(());
            }
            let (rem, sep, w) = (tx.tmp(1), tx.tmp(1), tx.tmp(3));
            tx.copy(rem, v);
            tx.constant(r, Const::text(""));
            tx.constant(sep, Const::text(""));
            let zero = members.iter().find(|(_, x)| *x == 0).map(|(m, _)| m.clone());
            let nonzero = tx.label();
            tx.constant(k, Const::Int(0));
            tx.compare(c, Compare::Ne, v, k);
            tx.branch(c, true, nonzero);
            match zero {
                Some(m) => tx.constant(r, Const::text(&m)),
                None => tx.constant(r, Const::text("0")),
            }
            tx.emit(Op::Return { values: Args::one(r) });
            tx.bind(nonzero);
            for (member, value) in members.iter().filter(|(_, x)| *x != 0) {
                let skip = tx.label();
                tx.constant(k, Const::Int(*value));
                tx.binary(c, Arith::And, v, k);
                tx.compare(c, Compare::Eq, c, k);
                tx.branch(c, false, skip);
                tx.copy(w, r);
                tx.copy(w + 1, sep);
                tx.constant(w + 2, Const::text(member));
                tx.emit(Op::Concat { dst: r, parts: vec![w, w + 1, w + 2] });
                tx.constant(sep, Const::text(", "));
                tx.constant(k, Const::Int(!*value));
                tx.binary(rem, Arith::And, rem, k);
                tx.bind(skip);
            }
            let ok = tx.label();
            tx.constant(k, Const::Int(0));
            tx.compare(c, Compare::Eq, rem, k);
            tx.branch(c, true, ok);
            tx.library(r, I::ToText, [v]);
            tx.bind(ok);
            tx.emit(Op::Return { values: Args::one(r) });
            Ok(())
        })
    }
}


const MESSAGES: &[(&str, &str)] = &[
    ("System.DivideByZeroException", "Attempted to divide by zero."),
    ("System.IndexOutOfRangeException", "Index was outside the bounds of the array."),
    ("System.NullReferenceException", "Object reference not set to an instance of an object."),
    ("System.InvalidCastException", "Specified cast is not valid."),
    ("System.Collections.Generic.KeyNotFoundException", "The given key was not present in the dictionary."),
    ("System.OverflowException", "Arithmetic operation resulted in an overflow."),
    ("System.ArithmeticException", "Overflow or underflow in the arithmetic operation."),
    ("System.FormatException", "The input string was not in a correct format."),
    ("System.ArgumentNullException", "Value cannot be null."),
    ("System.ArgumentOutOfRangeException", "Specified argument was out of the range of valid values."),
    ("System.ArgumentException", "Value does not fall within the expected range."),
    ("System.ObjectDisposedException", "Cannot access a disposed object."),
    ("System.InvalidOperationException", "Operation is not valid due to the current state of the object."),
    ("System.NotImplementedException", "The method or operation is not implemented."),
    ("System.NotSupportedException", "Specified method is not supported."),
    ("System.OperationCanceledException", "The operation was canceled."),
    ("System.TimeoutException", "The operation has timed out."),
    ("System.AggregateException", "One or more errors occurred."),
];

impl<'g, 'r> Tx<'g, 'r> {
    /// `Exception.Message` of the exception in `R(src)`: its own text, or the standard one of its class.
    pub fn exception_message(&mut self, dst: usize, src: usize) {
        let (p, own, code, end, set, defaults) = (self.tmp(2), self.tmp(1), self.tmp(1), self.label(), self.label(), self.label());
        let exception = self.tmp(1);
        self.copy(exception, src);
        let src = exception;
        self.copy(p, src);
        self.constant(p + 1, Const::text("code"));
        self.library(code, I::RawGet, [p, p + 1]);
        self.branch_nil(code, false, defaults);
        self.constant(p + 1, Const::text("message"));
        self.library(own, I::RawGet, [p, p + 1]);
        self.branch_nil(own, false, set);
        self.bind(defaults);
        for &(class, message) in MESSAGES {
            let (next, c, flag) = (self.label(), self.tmp(1), self.tmp(1));
            self.get_global(c, class);
            self.emit(Op::InstanceOf { dst: flag, src, class: c });
            self.branch(flag, false, next);
            self.constant(dst, Const::text(message));
            self.jump(end);
            self.bind(next);
        }
        let t = self.tmp(3);
        self.constant(t, Const::text("Exception of type '"));
        self.type_name(t + 1, src);
        self.constant(t + 2, Const::text("' was thrown."));
        self.emit(Op::Concat { dst, parts: vec![t, t + 1, t + 2] });
        self.jump(end);
        self.bind(set);
        self.copy(dst, own);
        self.bind(end);
        self.exception_detail(dst, src);
    }

    /// Appends the parameter name and the offending value of an argument exception to the message in `R(dst)`.
    fn exception_detail(&mut self, dst: usize, src: usize) {
        let (p, param, actual, done, no_actual) = (self.tmp(2), self.tmp(1), self.tmp(1), self.label(), self.label());
        self.copy(p, src);
        self.constant(p + 1, Const::text("param"));
        self.library(param, I::RawGet, [p, p + 1]);
        self.branch_nil(param, true, done);
        let t = self.tmp(4);
        self.copy(t, dst);
        self.constant(t + 1, Const::text(" (Parameter '"));
        self.copy(t + 2, param);
        self.constant(t + 3, Const::text("')"));
        self.emit(Op::Concat { dst, parts: vec![t, t + 1, t + 2, t + 3] });
        self.constant(p + 1, Const::text("actual"));
        self.library(actual, I::RawGet, [p, p + 1]);
        self.branch_nil(actual, true, no_actual);
        let u = self.tmp(4);
        self.copy(u, dst);
        self.constant(u + 1, Const::text("\nActual value was "));
        self.copy(u + 2, actual);
        self.constant(u + 3, Const::text("."));
        self.emit(Op::Concat { dst, parts: vec![u, u + 1, u + 2, u + 3] });
        self.bind(no_actual);
        self.bind(done);
    }
}

impl<'r> Gen<'r> {
    pub(super) fn exception_to_string(&mut self) -> Result<FuncId, String> {
        self.synth("$exception.ToString", 1, |tx| {
            let (t, m) = (tx.tmp(3), tx.tmp(1));
            tx.type_name(t, 0);
            tx.constant(t + 1, Const::text(": "));
            tx.exception_message(m, 0);
            tx.copy(t + 2, m);
            tx.emit(Op::Concat { dst: t, parts: vec![t, t + 1, t + 2] });
            tx.emit(Op::Return { values: Args::one(t) });
            Ok(())
        })
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    /// `RuntimeHelpers.InitializeArray(array, handle)`: the blob of the field handle is decoded here, element by element.
    pub fn initialize_array(&mut self, a0: usize) -> Result<(), String> {
        let Some(elem) = self.last_elem else { return Err(format!("{}: InitializeArray of an array without a known element type", self.name)) };
        self.fill_from_field(a0, a0 + 1, elem)
    }

    /// The elements of the data blob of the field handle in `R(slot)`, stored into the array `R(a0)`.
    pub(super) fn fill_from_field(&mut self, a0: usize, slot: usize, elem: TypeId) -> Result<(), String> {
        let Some(&field) = self.field_handles.get(&slot) else {
            return Err(format!("{}: InitializeArray with a handle that is not a field token", self.name));
        };
        self.fill_from_data(a0, field, elem)
    }

    /// Stores the elements of the data of `field` into the list in `R(a0)`, read as `elem`.
    pub(super) fn fill_from_data(&mut self, a0: usize, field: crate::types::FieldId, elem: TypeId) -> Result<(), String> {
        use crate::types::Prim::*;
        let prim = self.g.rt.ts.prim_of_type(elem).ok_or_else(|| format!("{}: InitializeArray of non-primitive elements", self.name))?;
        let data = self.g.rt.ts.rva_data(field)?.ok_or_else(|| format!("{}: field without data", self.name))?;
        let width = match prim { Bool | I1 | U1 => 1, Char | I2 | U2 => 2, I4 | U4 | R4 => 4, _ => 8 };
        let (idx, val) = (self.tmp(1), self.tmp(1));
        for (i, chunk) in data.chunks_exact(width).enumerate() {
            let mut b = [0u8; 8];
            b[..width].copy_from_slice(chunk);
            let raw = u64::from_le_bytes(b);
            let c = match prim {
                Bool => Const::Int32(i32::from(chunk[0] != 0)),
                I1 => Const::Int32(i32::from(chunk[0] as i8)),
                U1 => Const::Int32(i32::from(chunk[0])),
                I2 => Const::Int32(i32::from(raw as u16 as i16)),
                U2 | Char => Const::Int32(raw as u16 as i32),
                I4 | U4 => Const::Int32(raw as u32 as i32),
                R4 => Const::Float32(f32::from_bits(raw as u32)),
                R8 => Const::Num(f64::from_bits(raw)),
                _ => Const::Int(raw as i64),
            };
            self.constant(val, c);
            self.constant(idx, Const::Int32(i as i32));
            self.emit(Op::SetIndex { on: a0, key: idx, src: val });
        }
        Ok(())
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    /// Storing something that is not text into an array made as `string[]` fails as covariance requires.
    pub(super) fn string_array_store_check(&mut self, arr: usize, v: usize) {
        let (name, want, f, tag, k, ok) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label());
        self.library(name, I::ClassName, [arr]);
        self.constant(want, Const::text("System.String[]"));
        self.compare(f, Compare::Eq, name, want);
        self.branch(f, false, ok);
        self.branch_nil(v, true, ok);
        self.library(tag, I::TagOf, [v]);
        self.int32(k, (abi::REF + 1 + u32::from(abi::ON_TEXT)) as i32);
        self.compare(f, Compare::Eq, tag, k);
        self.branch(f, true, ok);
        self.throw_new("System.ArrayTypeMismatchException", "Attempted to access an element as a type incompatible with the array.");
        self.bind(ok);
    }
}
