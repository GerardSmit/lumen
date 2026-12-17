//! Multicast delegates: a delegate is a function, a combination of several is a list of functions.
use super::calls::Fw;
use super::tx::Tx;
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::Intrinsic as I;
use lumen_vm::ir::{Arith, Compare, Const, Narrow, Op};

const LIST_TAG: i32 = (abi::REF + 1 + abi::ON_LIST as u32) as i32;

impl<'g, 'r> Tx<'g, 'r> {
    /// `R(dst)` is a boolean: whether `R(src)` is a combination of delegates.
    fn is_combination(&mut self, dst: usize, src: usize) {
        let (tag, k) = (self.tmp(1), self.tmp(1));
        self.library(tag, I::TagOf, [src]);
        self.int32(k, LIST_TAG);
        self.compare(dst, Compare::Eq, tag, k);
    }

    /// `Invoke`: R(a0) is the delegate, the arguments follow. The result of the last one is kept.
    pub fn invoke_delegate(&mut self, a0: usize, n: usize, ret: bool) {
        let (c, single, end) = (self.tmp(1), self.label(), self.label());
        self.is_combination(c, a0);
        self.branch(c, false, single);
        let (lst, len, i, cmp, top, done) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
        let w = self.tmp(n + 1);
        self.constant(w, Const::Nil);
        self.copy(lst, a0);
        self.emit(Op::Length { dst: len, src: lst });
        self.int32(i, 0);
        self.bind(top);
        self.compare(cmp, Compare::Lt, i, len);
        self.branch(cmp, false, done);
        self.emit(Op::GetIndex { dst: w, on: lst, key: i });
        for j in 1..n { self.copy(w + j, a0 + j); }
        self.call_at(w, n - 1, ret);
        self.binary(i, Arith::Add, i, Const::Int32(1));
        self.jump(top);
        self.bind(done);
        if ret { self.copy(a0, w); }
        self.jump(end);
        self.bind(single);
        self.call_at(a0, n - 1, ret);
        self.bind(end);
    }

    fn append_flat(&mut self, list: usize, item: usize) {
        let (c, single, done, p, r) = (self.tmp(1), self.label(), self.label(), self.tmp(2), self.tmp(1));
        self.is_combination(c, item);
        self.branch(c, false, single);
        self.copy(p, list);
        self.copy(p + 1, item);
        self.library(r, I::ListExtend, [p, p + 1]);
        self.jump(done);
        self.bind(single);
        self.copy(p, list);
        self.copy(p + 1, item);
        self.library(r, I::ListPush, [p, p + 1]);
        self.bind(done);
    }

    /// `R(a0)` is 1 when the delegates `R(a0)` and `R(a0 + 1)` are equal: the same function, or
    /// combinations of equal length whose functions are pairwise the same.
    fn delegates_equal(&mut self, a0: usize) {
        let (la, lb, differ, same, end) = (self.tmp(1), self.tmp(1), self.label(), self.label(), self.label());
        let (a, b) = (self.tmp(1), self.tmp(1));
        self.copy(a, a0);
        self.copy(b, a0 + 1);
        self.is_combination(la, a);
        self.is_combination(lb, b);
        let (both, single) = (self.label(), self.label());
        self.branch(la, true, both);
        self.jump(single);
        self.bind(both);
        self.branch(lb, false, differ);
        let (na, nb, c, i, x, y, top) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label());
        self.emit(Op::Length { dst: na, src: a });
        self.emit(Op::Length { dst: nb, src: b });
        self.compare(c, Compare::Eq, na, nb);
        self.branch(c, false, differ);
        self.int32(i, 0);
        self.bind(top);
        self.compare(c, Compare::Lt, i, na);
        self.branch(c, false, same);
        self.emit(Op::GetIndex { dst: x, on: a, key: i });
        self.emit(Op::GetIndex { dst: y, on: b, key: i });
        self.compare(c, Compare::Eq, x, y);
        self.branch(c, false, differ);
        self.binary(i, Arith::Add, i, Const::Int32(1));
        self.jump(top);
        self.bind(single);
        self.compare(c, Compare::Eq, a, b);
        self.convert(a0, c, abi::INT32, Narrow::Wrap);
        self.jump(end);
        self.bind(same);
        self.int32(a0, 1);
        self.jump(end);
        self.bind(differ);
        self.int32(a0, 0);
        self.bind(end);
    }

    pub fn delegate_framework(&mut self, fw: &Fw, a0: usize, _n: usize) -> Result<bool, String> {
        if !matches!(fw.owner.as_str(), "System.Delegate" | "System.MulticastDelegate") { return Ok(false); }
        match fw.name.as_str() {
            "op_Equality" | "Equals" if fw.params.len() == if fw.has_this { 1 } else { 2 } => {
                self.delegates_equal(a0);
                Ok(true)
            }
            "op_Inequality" if fw.params.len() == 2 => {
                self.delegates_equal(a0);
                self.binary(a0, Arith::Xor, a0, Const::Int32(1));
                Ok(true)
            }
            "get_Method" | "GetMethodInfo" => {
                self.library(a0, I::FunctionName, [a0]);
                Ok(true)
            }
            "Combine" if fw.params.len() == 2 => {
                let (a_nil, b_nil, end) = (self.label(), self.label(), self.label());
                let res = self.tmp(1);
                self.branch_nil(a0, true, a_nil);
                self.branch_nil(a0 + 1, true, b_nil);
                self.emit(Op::New { dst: res, kind: abi::LIST, items: vec![] });
                self.append_flat(res, a0);
                self.append_flat(res, a0 + 1);
                self.copy(a0, res);
                self.jump(end);
                self.bind(a_nil);
                self.copy(a0, a0 + 1);
                self.bind(b_nil);
                self.bind(end);
                Ok(true)
            }
            "Remove" if fw.params.len() == 2 => {
                let (keep, end) = (self.label(), self.label());
                let (res, p, idx, zero, c, r) = (self.tmp(1), self.tmp(2), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                self.branch_nil(a0, true, end);
                self.branch_nil(a0 + 1, true, end);
                self.emit(Op::New { dst: res, kind: abi::LIST, items: vec![] });
                self.append_flat(res, a0);
                self.copy(p, res);
                self.copy(p + 1, a0 + 1);
                self.library(idx, I::ListLastIndexOf, [p, p + 1]);
                self.int32(zero, 0);
                self.compare(c, Compare::Lt, idx, zero);
                self.branch(c, true, end);
                self.copy(p + 1, idx);
                self.library(r, I::ListRemoveAt, [p, p + 1]);
                let (len, one, many, single) = (self.tmp(1), self.tmp(1), self.label(), self.label());
                self.emit(Op::Length { dst: len, src: res });
                self.compare(c, Compare::Eq, len, zero);
                self.branch(c, false, single);
                self.constant(a0, Const::Nil);
                self.jump(keep);
                self.bind(single);
                self.int32(one, 1);
                self.compare(c, Compare::Eq, len, one);
                self.branch(c, false, many);
                self.emit(Op::GetIndex { dst: a0, on: res, key: zero });
                self.jump(keep);
                self.bind(many);
                self.copy(a0, res);
                self.bind(keep);
                self.bind(end);
                Ok(true)
            }
            "GetInvocationList" => {
                let (res, single, end, c) = (self.tmp(1), self.label(), self.label(), self.tmp(1));
                self.is_combination(c, a0);
                self.branch(c, false, single);
                self.jump(end);
                self.bind(single);
                self.emit(Op::New { dst: res, kind: abi::LIST, items: vec![] });
                self.append_flat(res, a0);
                self.copy(a0, res);
                self.bind(end);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}
