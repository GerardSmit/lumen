//! Array statics, span searches and orderings, array pools and the runtime helpers that read or write
//! elements in bulk: each public operation is a loop over the library's lists, so no raw memory body is
//! compiled.
use super::calls::Fw;
use super::span::{is_span, ARRAY, LENGTH, START};
use super::tx::{text, Rep, Tx};
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::{Intrinsic as I, Service};
use lumen_vm::bytecode::jit::llvm::dynamic::{Const, Step};

const EQ: u32 = 0;
const NE: u32 = 1;
const LT: u32 = 2;
const GT: u32 = 4;
const MIN_POOLED: i32 = 16;

fn is_span_param(p: &str) -> bool {
    p.starts_with("System.Span`1<") || p.starts_with("System.ReadOnlySpan`1<")
}

fn is_array_param(p: &str) -> bool {
    p.ends_with("Array") || p.ends_with("[]")
}

impl<'g, 'r> Tx<'g, 'r> {
    pub(super) fn span_triplet(&mut self, span: usize) -> (usize, usize, usize) {
        let (a, s, l) = (self.tmp(1), self.tmp(1), self.tmp(1));
        self.span_part(a, span, ARRAY);
        self.span_part(s, span, START);
        self.span_part(l, span, LENGTH);
        (a, s, l)
    }

    fn length_of(&mut self, dst: usize, table: usize) {
        self.svc(Service::Len, dst, table, 0, 0);
        self.convert(dst, dst, abi::INT32, 0);
    }

    /// `R(dst)` = INT32 1 when the `len` elements of `a` from `ai` equal those of `b` from `bi`.
    fn run_equal(&mut self, dst: usize, a: usize, ai: usize, b: usize, bi: usize, len: usize) {
        let (i, c, k, x, y, top, end, no) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label(), self.label());
        self.int32(dst, 1);
        self.int32(i, 0);
        self.bind(top);
        self.compare(c, i, len, LT);
        self.branch(c, false, end);
        self.arith(k, ai, i, 0);
        self.svc(Service::GetIndex, x, a, k, 0);
        self.arith(k, bi, i, 0);
        self.svc(Service::GetIndex, y, b, k, 0);
        self.compare(c, x, y, NE);
        self.branch(c, true, no);
        self.arith_k(i, i, Const::Int32(1), 0);
        self.jump(top);
        self.bind(no);
        self.int32(dst, 0);
        self.bind(end);
    }

    /// `R(dst)` = the text of a `ReadOnlySpan<char>` or `Span<char>`.
    pub(super) fn span_to_text(&mut self, dst: usize, span: usize) {
        let list = self.tmp(1);
        self.span_to_list(list, span);
        self.array_to_text(dst, list);
    }

    /// `R(dst)` = the position (relative to `R(start)`) of the first or last match of `R(needle)`, a value
    /// or a span when `many`, among the `R(len)` elements of `R(table)` from `R(start)`, or -1.
    fn search_run(&mut self, dst: usize, table: usize, start: usize, len: usize, needle: usize, many: bool, last: bool) {
        let (end, top, next) = (self.label(), self.label(), self.label());
        let (i, c, zero, limit, pos) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
        self.int32(dst, -1);
        self.int32(zero, 0);
        let (na, ns, nl) = if many { self.span_triplet(needle) } else { (0, 0, 0) };
        if many {
            self.arith(limit, len, nl, 1);
            self.compare(c, limit, zero, LT);
            self.branch(c, true, end);
        } else {
            self.arith_k(limit, len, Const::Int32(1), 1);
        }
        if last { self.copy(i, limit); } else { self.copy(i, zero); }
        self.bind(top);
        if last { self.compare(c, i, zero, LT); } else { self.compare(c, i, limit, GT); }
        self.branch(c, true, end);
        self.arith(pos, start, i, 0);
        if many {
            let r = self.tmp(1);
            self.run_equal(r, table, pos, na, ns, nl);
            self.branch(r, false, next);
        } else {
            let v = self.tmp(1);
            self.svc(Service::GetIndex, v, table, pos, 0);
            self.compare(c, v, needle, NE);
            self.branch(c, true, next);
        }
        self.copy(dst, i);
        self.jump(end);
        self.bind(next);
        self.arith_k(i, i, Const::Int32(1), if last { 1 } else { 0 });
        self.jump(top);
        self.bind(end);
    }

    fn reverse_run(&mut self, table: usize, start: usize, len: usize) {
        let (i, j, c, ki, kj, x, y, top, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
        self.int32(i, 0);
        self.arith_k(j, len, Const::Int32(1), 1);
        self.bind(top);
        self.compare(c, i, j, LT);
        self.branch(c, false, end);
        self.arith(ki, start, i, 0);
        self.arith(kj, start, j, 0);
        self.svc(Service::GetIndex, x, table, ki, 0);
        self.svc(Service::GetIndex, y, table, kj, 0);
        self.svc(Service::SetIndex, y, table, ki, 0);
        self.svc(Service::SetIndex, x, table, kj, 0);
        self.arith_k(i, i, Const::Int32(1), 0);
        self.arith_k(j, j, Const::Int32(1), 1);
        self.jump(top);
        self.bind(end);
    }

    /// Sorts `R(len)` elements of `R(table)` from `R(start)`, with the comparison in `R(cmp)` when given.
    fn sort_run(&mut self, table: usize, start: usize, len: usize, cmp: Option<usize>) {
        let (list, zero, p, sorted) = (self.tmp(1), self.tmp(1), self.tmp(2), self.tmp(1));
        self.int32(zero, 0);
        self.svck(Service::NewFilled, list, len, 0, Const::Nil);
        self.move_run(list, zero, table, start, len);
        self.copy(p, list);
        if let Some(c) = cmp { self.copy(p + 1, c); }
        self.intr(sorted, I::ListSort, p, if cmp.is_some() { 2 } else { 1 });
        self.move_run(table, start, list, zero, len);
    }

    /// `R(dst)` = the default element for the value in `R(x)`: zero of its number kind, else nothing.
    fn default_like(&mut self, dst: usize, x: usize) {
        let (t, k, c, whole, real, single, done) = (self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label(), self.label(), self.label());
        self.load(dst, Const::Nil);
        self.branch_nil(x, true, done);
        self.intr(t, I::TagOf, x, 1);
        for tag in [abi::INT, abi::INT32] {
            self.load(k, Const::Int(i64::from(tag)));
            self.compare(c, t, k, EQ);
            self.branch(c, true, whole);
        }
        self.load(k, Const::Int(i64::from(abi::NUM)));
        self.compare(c, t, k, EQ);
        self.branch(c, true, real);
        self.load(k, Const::Int(i64::from(abi::FLOAT32)));
        self.compare(c, t, k, EQ);
        self.branch(c, true, single);
        self.jump(done);
        self.bind(whole);
        self.arith(dst, x, x, 1);
        self.jump(done);
        self.bind(real);
        self.load(dst, Const::Num(0.0));
        self.jump(done);
        self.bind(single);
        self.load(dst, Const::Float32(0.0));
        self.bind(done);
    }

    fn clear_run(&mut self, table: usize, start: usize, len: usize) {
        let (i, c, k, x, z, top, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
        self.int32(i, 0);
        self.bind(top);
        self.compare(c, i, len, LT);
        self.branch(c, false, end);
        self.arith(k, start, i, 0);
        self.svc(Service::GetIndex, x, table, k, 0);
        self.default_like(z, x);
        self.svc(Service::SetIndex, z, table, k, 0);
        self.arith_k(i, i, Const::Int32(1), 0);
        self.jump(top);
        self.bind(end);
    }

    /// Fails with an out of range error unless `0 <= start`, `0 <= count` and `start + count <= length`.
    fn range_within(&mut self, start: usize, count: usize, length: usize) {
        self.span_check(start, count, length);
    }

    fn span_members(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let (owner, name) = (fw.owner.as_str(), fw.name.as_str());
        let ps: Vec<&str> = fw.params.iter().map(String::as_str).collect();
        let on_span = is_span(owner);
        let first_is_span = ps.first().is_some_and(|p| is_span_param(p));
        if !on_span && !(owner == "System.MemoryExtensions" && first_is_span) { return Ok(false); }
        if name != "ToString" && self.span_element_rep(fw).is_ok_and(|r| r.is_struct()) { return Ok(false); }
        let hay = a0;
        match (name, ps.as_slice()) {
            ("ToString", []) if on_span => {
                if self.span_element_rep(fw).is_ok_and(|r| r == super::tx::Rep::Char) {
                    self.span_to_text(a0, hay);
                } else {
                    let element = fw.owner_type.and_then(|o| self.g.rt.ts.ty(o).generic_args.first().copied()).ok_or("Span.ToString without an element type")?;
                    let full = self.g.rt.ts.ty(element).name.to_string();
                    let simple = full.rsplit(['.', '+']).next().unwrap_or(&full).to_string();
                    let family = if owner == "System.Span`1" { "Span" } else { "ReadOnlySpan" };
                    let (len, tail) = (self.tmp(1), self.tmp(1));
                    self.span_part(len, hay, LENGTH);
                    self.intr(len, I::ToText, len, 1);
                    self.load(a0, text(&format!("System.{family}<{simple}>[")));
                    self.load(tail, text("]"));
                    self.concat_onto(a0, len);
                    self.concat_onto(a0, tail);
                }
            }
            ("Reverse", _) if n == 1 => {
                let (arr, start, len) = self.span_triplet(hay);
                self.reverse_run(arr, start, len);
            }
            ("Sort", [_]) | ("Sort", [_, _]) if !on_span => {
                let (arr, start, len) = self.span_triplet(hay);
                self.sort_run(arr, start, len, if n == 2 { Some(a0 + 1) } else { None });
            }
            ("IndexOf" | "LastIndexOf" | "Contains", [_, v]) => {
                let many = is_span_param(v);
                let (arr, start, len) = self.span_triplet(hay);
                self.search_run(a0, arr, start, len, a0 + 1, many, name == "LastIndexOf");
                if name == "Contains" {
                    let zero = self.tmp(1);
                    self.int32(zero, 0);
                    self.compare(a0, a0, zero, 5);
                    self.convert(a0, a0, abi::INT32, 0);
                }
            }
            ("SequenceEqual", [_, _]) => {
                let ((aa, a_s, al), (ba, bs, bl)) = (self.span_triplet(a0), self.span_triplet(a0 + 1));
                let (c, r, no, end) = (self.tmp(1), self.tmp(1), self.label(), self.label());
                self.compare(c, al, bl, NE);
                self.branch(c, true, no);
                self.run_equal(r, aa, a_s, ba, bs, bl);
                self.copy(a0, r);
                self.jump(end);
                self.bind(no);
                self.int32(a0, 0);
                self.bind(end);
            }
            ("StartsWith" | "EndsWith", [_, _]) => {
                let ((aa, a_s, al), (ba, bs, bl)) = (self.span_triplet(a0), self.span_triplet(a0 + 1));
                let (c, r, no, end, at) = (self.tmp(1), self.tmp(1), self.label(), self.label(), self.tmp(1));
                self.compare(c, bl, al, GT);
                self.branch(c, true, no);
                if name == "StartsWith" {
                    self.copy(at, a_s);
                } else {
                    self.arith(at, al, bl, 1);
                    self.arith(at, a_s, at, 0);
                }
                self.run_equal(r, aa, at, ba, bs, bl);
                self.copy(a0, r);
                self.jump(end);
                self.bind(no);
                self.int32(a0, 0);
                self.bind(end);
            }
            ("TryCopyTo", [_]) if on_span => {
                let ((sa, ss, sl), (da, ds, dl)) = (self.span_triplet(a0), self.span_triplet(a0 + 1));
                let (c, no, end) = (self.tmp(1), self.label(), self.label());
                self.compare(c, sl, dl, GT);
                self.branch(c, true, no);
                self.move_run(da, ds, sa, ss, sl);
                self.int32(a0, 1);
                self.jump(end);
                self.bind(no);
                self.int32(a0, 0);
                self.bind(end);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn array_members(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let name = fw.name.as_str();
        let ps: Vec<&str> = fw.params.iter().map(String::as_str).collect();
        match (name, ps.as_slice()) {
            ("Clear", [a]) if is_array_param(a) => {
                let (zero, len) = (self.tmp(1), self.tmp(1));
                self.null_check(a0);
                self.int32(zero, 0);
                self.length_of(len, a0);
                self.clear_run(a0, zero, len);
            }
            ("Clear", [a, "i4", "i4"]) if is_array_param(a) => {
                let len = self.tmp(1);
                self.null_check(a0);
                self.length_of(len, a0);
                self.range_within(a0 + 1, a0 + 2, len);
                self.clear_run(a0, a0 + 1, a0 + 2);
            }
            ("Fill", [a, _, "i4", "i4"]) if is_array_param(a) => {
                let len = self.tmp(1);
                self.null_check(a0);
                self.length_of(len, a0);
                self.range_within(a0 + 2, a0 + 3, len);
                let (i, c, k, top, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
                self.int32(i, 0);
                self.bind(top);
                self.compare(c, i, a0 + 3, LT);
                self.branch(c, false, end);
                self.arith(k, a0 + 2, i, 0);
                self.svc(Service::SetIndex, a0 + 1, a0, k, 0);
                self.arith_k(i, i, Const::Int32(1), 0);
                self.jump(top);
                self.bind(end);
            }
            ("Reverse", [a, "i4", "i4"]) if is_array_param(a) => {
                let len = self.tmp(1);
                self.null_check(a0);
                self.length_of(len, a0);
                self.range_within(a0 + 1, a0 + 2, len);
                self.reverse_run(a0, a0 + 1, a0 + 2);
            }
            ("Sort", [a, "i4", "i4"]) if is_array_param(a) => {
                let len = self.tmp(1);
                self.null_check(a0);
                self.length_of(len, a0);
                self.range_within(a0 + 1, a0 + 2, len);
                self.sort_run(a0, a0 + 1, a0 + 2, None);
            }
            ("IndexOf" | "LastIndexOf", [a, _]) if is_array_param(a) && (name == "LastIndexOf" || n == 2) => {
                let (zero, len, found) = (self.tmp(1), self.tmp(1), self.tmp(1));
                self.null_check(a0);
                self.int32(zero, 0);
                self.length_of(len, a0);
                self.search_run(found, a0, zero, len, a0 + 1, false, name == "LastIndexOf");
                self.copy(a0, found);
            }
            ("IndexOf", [a, _, "i4"]) | ("IndexOf", [a, _, "i4", "i4"]) if is_array_param(a) => {
                let (len, count, zero) = (self.tmp(1), self.tmp(1), self.tmp(1));
                self.null_check(a0);
                self.length_of(len, a0);
                if n == 4 {
                    self.copy(count, a0 + 3);
                } else {
                    self.arith(count, len, a0 + 2, 1);
                }
                self.int32(zero, 0);
                self.range_within(a0 + 2, count, len);
                let (rel, start) = (self.tmp(1), self.tmp(1));
                self.copy(start, a0 + 2);
                let hit = self.tmp(1);
                self.search_run(rel, a0, start, count, a0 + 1, false, false);
                let (none, end) = (self.label(), self.label());
                self.compare(hit, rel, zero, LT);
                self.branch(hit, true, none);
                self.arith(a0, rel, start, 0);
                self.jump(end);
                self.bind(none);
                self.int32(a0, -1);
                self.bind(end);
            }
            ("BinarySearch", [a, _]) | ("BinarySearch", [a, "i4", "i4", _]) if is_array_param(a) => {
                let (lo, hi, mid, c, e, one, top, end, found, less) =
                    (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label(), self.label(), self.label());
                let value = if n == 2 { a0 + 1 } else { a0 + 3 };
                self.null_check(a0);
                self.int32(one, 1);
                if n == 2 {
                    self.int32(lo, 0);
                    self.length_of(hi, a0);
                    self.arith(hi, hi, one, 1);
                } else {
                    let len = self.tmp(1);
                    self.length_of(len, a0);
                    self.range_within(a0 + 1, a0 + 2, len);
                    self.copy(lo, a0 + 1);
                    self.arith(hi, lo, a0 + 2, 0);
                    self.arith(hi, hi, one, 1);
                }
                self.bind(top);
                self.compare(c, lo, hi, GT);
                self.branch(c, true, end);
                self.arith(mid, lo, hi, 0);
                self.arith_k(mid, mid, Const::Int32(1), abi::ARITH_SHR);
                self.svc(Service::GetIndex, e, a0, mid, 0);
                self.compare(c, e, value, EQ);
                self.branch(c, true, found);
                self.compare(c, e, value, LT);
                self.branch(c, true, less);
                self.arith(hi, mid, one, 1);
                self.jump(top);
                self.bind(less);
                self.arith(lo, mid, one, 0);
                self.jump(top);
                self.bind(found);
                self.copy(a0, mid);
                let done = self.label();
                self.jump(done);
                self.bind(end);
                self.int32(c, -1);
                self.arith(a0, c, lo, 1);
                self.bind(done);
            }
            ("GetValue", [_]) if fw.has_this => {
                self.null_check(a0);
                self.svc(Service::GetIndex, a0, a0, a0 + 1, 0);
            }
            ("SetValue", ["object", _]) if fw.has_this => {
                self.null_check(a0);
                self.svc(Service::SetIndex, a0 + 1, a0, a0 + 2, 0);
            }
            ("CopyTo", ["System.Array", "i4"]) if fw.has_this => {
                let (zero, len) = (self.tmp(1), self.tmp(1));
                self.null_check(a0);
                self.null_check(a0 + 1);
                self.int32(zero, 0);
                self.length_of(len, a0);
                let total = self.tmp(1);
                self.length_of(total, a0 + 1);
                self.range_within(a0 + 2, len, total);
                self.move_run(a0 + 1, a0 + 2, a0, zero, len);
            }
            ("get_LongLength", []) if fw.has_this => {
                self.svc(Service::Len, a0, a0, 0, 0);
                self.convert(a0, a0, abi::INT, 0);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub(super) fn arrays_framework(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let (owner, name) = (fw.owner.as_str(), fw.name.as_str());
        let ps: Vec<&str> = fw.params.iter().map(String::as_str).collect();
        match (owner, name, ps.as_slice()) {
            ("System.Array", method, _) if method != "CreateInstance" => return self.array_members(fw, a0, n),
            ("System.Buffers.ArrayPool`1", "get_Shared", []) | ("System.Buffers.ArrayPool`1", "Create", _) => {
                self.svc(Service::New, a0, a0, 0, abi::OBJECT);
            }
            ("System.Buffers.ArrayPool`1", "Rent", ["i4"]) => {
                let t = *fw.targs.first().ok_or("ArrayPool without an element type")?;
                let rep = self.rep_of_type(t)?;
                if rep.is_struct() { return Err("ArrayPool of a struct element".into()); }
                let (len, c, top, end) = (self.tmp(1), self.tmp(1), self.label(), self.label());
                self.int32(len, MIN_POOLED);
                self.bind(top);
                self.compare(c, len, a0 + 1, LT);
                self.branch(c, false, end);
                self.arith_k(len, len, Const::Int32(1), abi::ARITH_SHL);
                self.jump(top);
                self.bind(end);
                self.svck(Service::NewFilled, a0, len, 0, Self::default_const(rep));
            }
            ("System.Buffers.ArrayPool`1", "Return", [_, "bool"]) => {}
            ("System.Runtime.CompilerServices.RuntimeHelpers", "CreateSpan", [_]) => {
                let t = *fw.targs.first().ok_or("CreateSpan without an element type")?;
                let field = *self.field_handles.get(&a0).ok_or("CreateSpan with a handle that is not a field token")?;
                let width = self.element_width(t)?;
                let data = self.g.rt.ts.rva_data(field)?.ok_or("CreateSpan of a field without data")?;
                let count = data.len() / width;
                let (len, arr, span) = (self.tmp(1), self.tmp(1), self.tmp(1));
                self.int32(len, count as i32);
                self.svck(Service::NewFilled, arr, len, 0, Const::Nil);
                self.fill_from_field(arr, a0, t)?;
                self.whole_span(span, arr);
                self.copy(a0, span);
            }
            ("System.Collections.Generic.List`1", "Slice", ["i4", "i4"]) => {
                let (total, zero, part) = (self.tmp(1), self.tmp(1), self.tmp(1));
                self.null_check(a0);
                self.int32(zero, 0);
                self.length_of(total, a0);
                self.span_check(a0 + 1, a0 + 2, total);
                self.svck(Service::NewFilled, part, a0 + 2, 0, Const::Nil);
                self.move_run(part, zero, a0, a0 + 1, a0 + 2);
                self.copy(a0, part);
            }
            ("System.GC", "AllocateUninitializedArray" | "AllocateArray", ["i4", "bool"]) => {
                let t = *fw.targs.first().ok_or("GC.AllocateArray without an element type")?;
                let rep = self.rep_of_type(t)?;
                let len = self.tmp(1);
                self.copy(len, a0);
                if let Rep::Struct(st) = rep {
                    self.svck(Service::NewFilled, a0, len, 0, Const::Nil);
                    self.fill_array_structs(a0, len, st)?;
                } else {
                    self.svck(Service::NewFilled, a0, len, 0, Self::default_const(rep));
                }
                self.name_array(a0, t);
            }
            ("System.Array", "CreateInstance", ["System.Type", rest @ ..]) if !fw.has_this && (rest == ["i4[]"] || (!rest.is_empty() && rest.iter().all(|p| *p == "i4"))) => {
                let (default, dims) = (self.tmp(1), self.tmp(1));
                self.default_for_type_name(default, a0);
                if rest == ["i4[]"] {
                    self.copy(dims, a0 + 1);
                } else {
                    self.svc(Service::New, dims, a0 + 1, rest.len(), abi::LIST);
                }
                let key = self.g.array_creator()?;
                let depth = self.tmp(1);
                self.int32(depth, 0);
                self.call_key(key, &[default, dims, depth], Some(a0));
            }
            ("System.Runtime.CompilerServices.RuntimeHelpers", "GetSubArray", [_, _]) => {
                let (len, zero, rs, re, s, e, count, part) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                self.null_check(a0);
                self.int32(zero, 0);
                self.length_of(len, a0);
                let (start_key, end_key) = (self.real_field("System.Range", "Start"), self.real_field("System.Range", "End"));
                self.get_field(rs, a0 + 1, &start_key);
                self.get_field(re, a0 + 1, &end_key);
                self.index_offset(s, rs, len);
                self.index_offset(e, re, len);
                self.arith(count, e, s, 1);
                self.span_check(s, count, len);
                self.svck(Service::NewFilled, part, count, 0, Const::Nil);
                self.move_run(part, zero, a0, s, count);
                self.copy(a0, part);
            }
            (o, ".ctor", [p]) if is_span(o) && p.ends_with('&') => {
                let (s, one) = (self.tmp(1), self.tmp(1));
                self.int32(one, 1);
                self.ref_span(s, a0 + 1, one);
                self.store_through(a0, s);
            }
            (o, ".ctor", [p, "i4"]) if is_span(o) && p.ends_with('&') => {
                let s = self.tmp(1);
                self.ref_span(s, a0 + 1, a0 + 2);
                self.store_through(a0, s);
            }
            ("System.Runtime.InteropServices.MemoryMarshal", "CreateSpan" | "CreateReadOnlySpan", [_, "i4"]) => {
                let s = self.tmp(1);
                self.ref_span(s, a0, a0 + 1);
                self.copy(a0, s);
            }
            ("System.Runtime.InteropServices.MemoryMarshal", "GetArrayDataReference", [_]) => {
                let (zero, p) = (self.tmp(1), self.tmp(2));
                self.int32(zero, 0);
                self.copy(p, a0);
                self.copy(p + 1, zero);
                self.svc(Service::New, a0, p, 2, abi::LIST);
            }
            ("System.Runtime.InteropServices.MemoryMarshal", "GetReference" | "GetNonNullPinnableReference", [_]) => {
                let (arr, start, p) = (self.tmp(1), self.tmp(1), self.tmp(2));
                self.span_part(arr, a0, ARRAY);
                self.span_part(start, a0, START);
                self.copy(p, arr);
                self.copy(p + 1, start);
                self.svc(Service::New, a0, p, 2, abi::LIST);
            }
            ("System.Runtime.InteropServices.CollectionsMarshal", "AsSpan", [_]) => {
                let s = self.tmp(1);
                self.whole_span(s, a0);
                self.copy(a0, s);
            }
            ("System.MemoryExtensions", m, [x, y, c])
                if (x.starts_with("System.ReadOnlySpan`1<char>") || x.starts_with("System.Span`1<char>"))
                    && (y.starts_with("System.ReadOnlySpan`1<char>") || y.starts_with("System.Span`1<char>"))
                    && c.ends_with("StringComparison") =>
            {
                let (t, u) = (self.tmp(1), self.tmp(1));
                self.span_to_text(t, a0);
                self.span_to_text(u, a0 + 1);
                self.copy(a0, t);
                self.copy(a0 + 1, u);
                let mut f = fw.clone();
                f.owner = "System.String".into();
                f.name = if m == "CompareTo" { "Compare".into() } else { m.into() };
                f.params = vec!["string".into(), "string".into(), (*c).into()];
                return self.strings_framework(&f, a0, n);
            }
            ("System.Runtime.CompilerServices.CastHelpers", "Box_Nullable", [_, _]) => self.deref(a0, a0 + 1),
            ("System.Runtime.CompilerServices.CastHelpers", "Unbox_Nullable", [_, _, _]) => self.store_through(a0, a0 + 2),
            _ => return self.span_members(fw, a0, n),
        }
        Ok(true)
    }

    /// `R(dst)` = the position an `Index` in `R(index)` has in a sequence of `R(len)` elements.
    fn index_offset(&mut self, dst: usize, index: usize, len: usize) {
        let (v, zero, c, forward, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
        let key = self.real_field("System.Index", "_value");
        self.get_field(v, index, &key);
        self.convert(v, v, abi::INT32, 0);
        self.int32(zero, 0);
        self.compare(c, v, zero, LT);
        self.branch(c, false, forward);
        self.arith(dst, len, v, 0);
        self.arith_k(dst, dst, Const::Int32(1), 0);
        self.jump(end);
        self.bind(forward);
        self.copy(dst, v);
        self.bind(end);
    }

    /// `R(dst)` = a span of `R(len)` elements starting at the element the reference `R(addr)` points to.
    pub(super) fn ref_span(&mut self, dst: usize, addr: usize, len: usize) {
        let (flag, table, key, v, one, zero, pair, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
        self.intr(flag, I::IsList, addr, 1);
        self.branch(flag, true, pair);
        self.deref(v, addr);
        self.svc(Service::New, one, v, 1, abi::LIST);
        self.int32(zero, 0);
        self.span_make(dst, one, zero, len);
        self.jump(end);
        self.bind(pair);
        self.span_part(table, addr, ARRAY);
        self.span_part(key, addr, START);
        self.span_make(dst, table, key, len);
        self.bind(end);
    }

    fn element_width(&mut self, t: crate::types::TypeId) -> Result<usize, String> {
        use crate::types::Prim::*;
        let prim = self.g.rt.ts.prim_of_type(t).ok_or("a span literal of non-primitive elements")?;
        Ok(match prim { Bool | I1 | U1 => 1, Char | I2 | U2 => 2, I4 | U4 | R4 => 4, _ => 8 })
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    /// `R(dst)` = the default value of the element type named by the text in `R(name)`.
    fn default_for_type_name(&mut self, dst: usize, name: usize) {
        let (k, c, end) = (self.tmp(1), self.tmp(1), self.label());
        self.load(dst, Const::Nil);
        let defaults: [(&str, Const); 12] = [
            ("System.Int32", Const::Int32(0)), ("System.UInt32", Const::Int32(0)), ("System.Int16", Const::Int32(0)),
            ("System.UInt16", Const::Int32(0)), ("System.Byte", Const::Int32(0)), ("System.SByte", Const::Int32(0)),
            ("System.Boolean", Const::Int32(0)), ("System.Char", Const::Int32(0)), ("System.Int64", Const::Int(0)),
            ("System.UInt64", Const::Int(0)), ("System.Double", Const::Num(0.0)), ("System.Single", Const::Float32(0.0)),
        ];
        for (type_name, value) in defaults {
            let next = self.label();
            self.load(k, text(type_name));
            self.compare(c, name, k, EQ);
            self.branch(c, false, next);
            self.load(dst, value);
            self.jump(end);
            self.bind(next);
        }
        self.bind(end);
    }
}

impl<'r> super::Gen<'r> {
    /// The function `(default, dimensions, depth)` that builds a rectangular array as lists of lists.
    pub(super) fn array_creator(&mut self) -> Result<u64, String> {
        self.synth("$array.create", 3, |tx| {
            let (len, i, c, one, next, last, elem, arr, top, end, deeper) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.label(), tx.label(), tx.label());
            tx.svc(Service::GetIndex, len, 1, 2, 0);
            tx.svck(Service::NewFilled, arr, len, 0, Const::Nil);
            tx.int32(one, 1);
            tx.arith(next, 2, one, 0);
            tx.svc(Service::Len, last, 1, 0, 0);
            tx.compare(c, next, last, 2);
            tx.branch(c, true, deeper);
            tx.int32(i, 0);
            tx.bind(top);
            tx.compare(c, i, len, 2);
            tx.branch(c, false, end);
            tx.svc(Service::SetIndex, 0, arr, i, 0);
            tx.arith(i, i, one, 0);
            tx.jump(top);
            tx.bind(deeper);
            let (top2, end2) = (tx.label(), tx.label());
            tx.int32(i, 0);
            tx.bind(top2);
            tx.compare(c, i, len, 2);
            tx.branch(c, false, end2);
            let key = tx.g.array_creator()?;
            tx.call_key(key, &[0, 1, next], Some(elem));
            tx.svc(Service::SetIndex, elem, arr, i, 0);
            tx.arith(i, i, one, 0);
            tx.jump(top2);
            tx.bind(end2);
            tx.bind(end);
            tx.out.push(Step::Return { src: Some(arr) });
            Ok(())
        })
    }
}
