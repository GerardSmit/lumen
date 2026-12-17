//! `Span<T>` and `ReadOnlySpan<T>`: a view held as the list `[array, start, length]`.
use super::calls::Fw;
use super::tx::{Rep, Tx};
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::Service;
use lumen_vm::bytecode::jit::llvm::dynamic::Const;

const EQ: u32 = 0;
const LT: u32 = 2;
const GT: u32 = 4;
pub(super) const ARRAY: i32 = 0;
pub(super) const START: i32 = 1;
pub(super) const LENGTH: i32 = 2;

pub(super) fn is_span(owner: &str) -> bool {
    matches!(owner, "System.Span`1" | "System.ReadOnlySpan`1" | "System.Memory`1" | "System.ReadOnlyMemory`1")
}

impl<'g, 'r> Tx<'g, 'r> {
    pub(super) fn span_part(&mut self, dst: usize, span: usize, part: i32) {
        let k = self.tmp(1);
        self.int32(k, part);
        self.svc(Service::GetIndex, dst, span, k, 0);
    }

    pub(super) fn span_make(&mut self, dst: usize, array: usize, start: usize, len: usize) {
        let p = self.tmp(3);
        self.copy(p, array);
        self.copy(p + 1, start);
        self.copy(p + 2, len);
        self.svc(Service::New, dst, p, 3, abi::LIST);
    }

    /// Fails with an out of range error unless `0 <= start <= length - len`.
    pub(super) fn span_check(&mut self, start: usize, len: usize, total: usize) {
        let (zero, c, end, ok) = (self.tmp(1), self.tmp(1), self.tmp(1), self.label());
        self.int32(zero, 0);
        let bad = self.label();
        self.compare(c, start, zero, LT);
        self.branch(c, true, bad);
        self.compare(c, len, zero, LT);
        self.branch(c, true, bad);
        self.arith(end, start, len, 0);
        self.compare(c, end, total, GT);
        self.branch(c, false, ok);
        self.bind(bad);
        self.fail(lumen_vm::aot_abi::BOUNDS);
        self.bind(ok);
    }

    /// A loop over `0..len` that runs `body(tx, i)`.
    pub(super) fn span_loop(&mut self, len: usize, body: impl FnOnce(&mut Self, usize)) {
        let (i, c, top, end) = (self.tmp(1), self.tmp(1), self.label(), self.label());
        self.int32(i, 0);
        self.bind(top);
        self.compare(c, i, len, LT);
        self.branch(c, false, end);
        body(self, i);
        self.arith_k(i, i, Const::Int32(1), 0);
        self.jump(top);
        self.bind(end);
    }

    pub(super) fn span_element_rep(&mut self, fw: &Fw) -> Result<Rep, String> {
        let t = fw.owner_type.and_then(|t| self.g.rt.ts.ty(t).generic_args.first().copied()).or_else(|| fw.targs.first().copied());
        match t {
            Some(t) => self.rep_of_type(t),
            None => Err(format!("{}::{} without an element type", fw.owner, fw.name)),
        }
    }

    /// `R(dst)` is a new array with the elements of the span `R(span)`.
    pub(super) fn span_to_list(&mut self, dst: usize, span: usize) {
        let (arr, start, len) = (self.tmp(1), self.tmp(1), self.tmp(1));
        self.span_part(arr, span, ARRAY);
        self.span_part(start, span, START);
        self.span_part(len, span, LENGTH);
        self.svck(Service::NewFilled, dst, len, 0, Const::Nil);
        self.span_loop(len, |tx, i| {
            let (k, v) = (tx.tmp(1), tx.tmp(1));
            tx.arith(k, start, i, 0);
            tx.svc(Service::GetIndex, v, arr, k, 0);
            tx.svc(Service::SetIndex, v, dst, i, 0);
        });
    }

    /// `R(dst)` = a span of no elements.
    pub(super) fn empty_span(&mut self, dst: usize) {
        let (arr, zero) = (self.tmp(1), self.tmp(1));
        self.svc(Service::New, arr, arr, 0, abi::LIST);
        self.int32(zero, 0);
        self.span_make(dst, arr, zero, zero);
    }

    pub(super) fn whole_span(&mut self, dst: usize, array: usize) {
        let (zero, len) = (self.tmp(1), self.tmp(1));
        self.int32(zero, 0);
        self.svc(Service::Len, len, array, 0, 0);
        self.span_make(dst, array, zero, len);
    }

    pub fn span_framework(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let (owner, name) = (fw.owner.as_str(), fw.name.as_str());
        if owner == "System.MemoryExtensions" {
            return match name {
                "AsSpan" | "AsMemory" => {
                    if fw.params.first().map(String::as_str) == Some("string") {
                        let t = self.tmp(1);
                        self.text_to_array(t, a0);
                        self.copy(a0, t);
                    }
                    let (arr, s) = (self.tmp(1), self.tmp(1));
                    self.copy(arr, a0);
                    self.whole_span(s, arr);
                    if n >= 2 {
                        let (len, total) = (self.tmp(1), self.tmp(1));
                        self.span_part(total, s, LENGTH);
                        if n == 2 {
                            self.arith(len, total, a0 + 1, 1);
                        } else {
                            self.copy(len, a0 + 2);
                        }
                        self.span_check(a0 + 1, len, total);
                        self.span_make(s, arr, a0 + 1, len);
                    }
                    self.copy(a0, s);
                    Ok(true)
                }
                _ => Ok(false),
            };
        }
        if !is_span(owner) { return Ok(false); }
        match (name, fw.params.as_slice()) {
            (".ctor", [p]) if p.ends_with("[]") => {
                let s = self.tmp(1);
                self.whole_span(s, a0 + 1);
                self.store_through(a0, s);
            }
            (".ctor", [p, _]) if p.ends_with('*') => {
                let (zero, s, view) = (self.tmp(1), self.tmp(1), self.tmp(1));
                let rep = self.span_element_rep(fw)?;
                match super::pointers::elem_code(rep) {
                    Some(code) => self.mem_cast(view, a0 + 1, code),
                    None => self.copy(view, a0 + 1),
                }
                self.int32(zero, 0);
                self.span_make(s, view, zero, a0 + 2);
                self.store_through(a0, s);
            }
            (".ctor", [_, _, _]) => {
                let (total, s) = (self.tmp(1), self.tmp(1));
                self.svc(Service::Len, total, a0 + 1, 0, 0);
                self.span_check(a0 + 2, a0 + 3, total);
                self.span_make(s, a0 + 1, a0 + 2, a0 + 3);
                self.store_through(a0, s);
            }
            ("op_Implicit", [p]) => {
                if p.ends_with("[]") {
                    let s = self.tmp(1);
                    self.whole_span(s, a0);
                    self.copy(a0, s);
                }
            }
            ("get_Span", []) => {}
            ("get_Empty", []) if !fw.has_this => self.empty_span(a0),
            ("get_Length", []) => self.span_part(a0, a0, LENGTH),
            ("get_IsEmpty", []) => {
                let (len, zero) = (self.tmp(1), self.tmp(1));
                self.span_part(len, a0, LENGTH);
                self.int32(zero, 0);
                self.compare(a0, len, zero, EQ);
                self.convert(a0, a0, abi::INT32, 0);
            }
            ("get_Item", [_]) => {
                let rep = self.span_element_rep(fw)?;
                let (arr, start, len) = (self.tmp(1), self.tmp(1), self.tmp(1));
                self.span_part(arr, a0, ARRAY);
                self.span_part(start, a0, START);
                self.span_part(len, a0, LENGTH);
                let one = self.tmp(1);
                self.int32(one, 1);
                self.span_check(a0 + 1, one, len);
                let k = self.tmp(1);
                self.arith(k, start, a0 + 1, 0);
                if rep.is_struct() || rep == Rep::Lib {
                    self.svc(Service::GetIndex, a0, arr, k, 0);
                } else {
                    self.pair(a0, arr, k);
                }
            }
            ("Slice", [_] | [_, _]) => {
                let (arr, start, len, total, ns, nl) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                self.span_part(arr, a0, ARRAY);
                self.span_part(start, a0, START);
                self.span_part(total, a0, LENGTH);
                if n == 2 {
                    self.arith(len, total, a0 + 1, 1);
                } else {
                    self.copy(len, a0 + 2);
                }
                self.span_check(a0 + 1, len, total);
                self.arith(ns, start, a0 + 1, 0);
                self.copy(nl, len);
                self.span_make(a0, arr, ns, nl);
            }
            ("ToArray", []) => {
                let r = self.tmp(1);
                self.span_to_list(r, a0);
                self.copy(a0, r);
            }
            ("CopyTo", [_]) => {
                let (sa, ss, sl, da, ds, dl) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                self.span_part(sa, a0, ARRAY);
                self.span_part(ss, a0, START);
                self.span_part(sl, a0, LENGTH);
                self.span_part(da, a0 + 1, ARRAY);
                self.span_part(ds, a0 + 1, START);
                self.span_part(dl, a0 + 1, LENGTH);
                let c = self.tmp(1);
                let ok = self.label();
                self.compare(c, sl, dl, GT);
                self.branch(c, false, ok);
                self.fail(lumen_vm::aot_abi::BOUNDS);
                self.bind(ok);
                self.span_loop(sl, |tx, i| {
                    let (k, v) = (tx.tmp(1), tx.tmp(1));
                    tx.arith(k, ss, i, 0);
                    tx.svc(Service::GetIndex, v, sa, k, 0);
                    tx.arith(k, ds, i, 0);
                    tx.svc(Service::SetIndex, v, da, k, 0);
                });
            }
            ("Fill", [_]) => {
                let (arr, start, len) = (self.tmp(1), self.tmp(1), self.tmp(1));
                self.span_part(arr, a0, ARRAY);
                self.span_part(start, a0, START);
                self.span_part(len, a0, LENGTH);
                self.span_loop(len, |tx, i| {
                    let k = tx.tmp(1);
                    tx.arith(k, start, i, 0);
                    tx.svc(Service::SetIndex, a0 + 1, arr, k, 0);
                });
            }
            ("Clear", []) => {
                let rep = self.span_element_rep(fw)?;
                let (arr, start, len, z) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                self.span_part(arr, a0, ARRAY);
                self.span_part(start, a0, START);
                self.span_part(len, a0, LENGTH);
                if rep.is_struct() { return Ok(false); }
                self.default(z, rep)?;
                self.span_loop(len, |tx, i| {
                    let k = tx.tmp(1);
                    tx.arith(k, start, i, 0);
                    tx.svc(Service::SetIndex, z, arr, k, 0);
                });
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    /// The compiler's helpers over `[InlineArray]` buffers: elements are the list in the buffer's one field.
    pub fn inline_array_call(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        if !fw.owner.starts_with("<PrivateImplementationDetails>") || !fw.name.starts_with("InlineArray") { return Ok(false); }
        let [buffer, element] = fw.targs.as_slice() else { return Ok(false) };
        let (buffer, element) = (*buffer, *element);
        let field = self.instance_fields(buffer);
        let [f] = field.as_slice() else { return Ok(false) };
        let name = self.field_name(*f);
        let rep = self.rep_of_type(element)?;
        let list = self.tmp(1);
        self.get_field(list, a0, &name);
        match (fw.name.as_str(), n) {
            ("InlineArrayFirstElementRef", 1) | ("InlineArrayElementRef" | "InlineArrayElement", 2) => {
                let k = self.tmp(1);
                if n == 1 { self.int32(k, 0); } else { self.copy(k, a0 + 1); }
                let by_value = rep.is_struct() || rep == Rep::Lib || fw.name == "InlineArrayElement";
                if by_value { self.svc(Service::GetIndex, a0, list, k, 0); } else { self.pair(a0, list, k); }
            }
            ("InlineArrayAsSpan" | "InlineArrayAsReadOnlySpan", 2) => {
                let zero = self.tmp(1);
                self.int32(zero, 0);
                self.span_make(a0, list, zero, a0 + 1);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}
