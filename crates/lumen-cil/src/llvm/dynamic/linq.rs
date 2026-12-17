//! LINQ over the library's iterators.
//!
//! A lazy query is a `$seq` object holding a maker function and its arguments. Every enumeration
//! calls the maker for a fresh iterator, so a query runs when it is enumerated and can be
//! enumerated again. Operators that pull one element at a time keep their state in a `$lq` object
//! whose step function the `$next` hook calls. Operators that need every element (ordering,
//! grouping, joins) collect them when the enumeration starts.
use super::calls::Fw;
use super::seq::{CLOSE_HOOK, ITERATE_HOOK, NEXT_HOOK};
use super::tx::{Rep, Tx};
use super::Gen;
use crate::types::{MethodImpl, TypeId};
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::Intrinsic as I;
use lumen_vm::ir::{run, Args, Arith, Compare, Const, FuncId, Label, Narrow, Op, Results};


pub(super) const SEQ_CLASS: &str = "$seq";
pub(super) const STATE_CLASS: &str = "$lq";
/// The field of a query that holds its maker, and the one that holds the maker's arguments.
pub(super) const MAKER: &str = "m";
const ARGS: &str = "x";
const GROUP_KEY: &str = "k";
const STEP: &str = "s";
const USER_TAG: i32 = (abi::REF + 1 + abi::ON_OBJECT as u32) as i32;
pub(super) const LOOKUP_NAME: &str = "$lookup";
const NO_ELEMENTS: &str = "Sequence contains no elements";
const NO_MATCH: &str = "Sequence contains no matching element";

impl<'r> Gen<'r> {
    /// The classes of lazy queries and of their iteration state, each with the hook it installs.
    pub(super) fn linq_classes(&mut self) -> Result<Vec<(&'static str, Vec<(String, FuncId)>)>, String> {
        let iterate = self.synth("$seq.iterate", 1, |tx| {
            let (m, r) = (tx.tmp(1), tx.tmp(1));
            tx.get_field(m, 0, MAKER);
            tx.call_value(m, &[0], Some(r));
            tx.give(r);
            Ok(())
        })?;
        let next = self.synth("$lq.next", 1, |tx| {
            let (s, r) = (tx.tmp(1), tx.tmp(1));
            tx.get_field(s, 0, STEP);
            tx.call_value(s, &[0], Some(r));
            tx.give(r);
            Ok(())
        })?;
        let close = self.synth("$lq.close", 1, |tx| {
            let (p, v, skip) = (tx.tmp(2), tx.tmp(1), tx.label());
            for field in ["a", "b"] {
                let next = tx.label();
                tx.copy(p, 0);
                tx.constant(p + 1, Const::text(field));
                tx.library(v, I::RawGet, [p, p + 1]);
                tx.branch_nil(v, true, next);
                tx.close_iter(v);
                tx.bind(next);
            }
            tx.bind(skip);
            tx.give(v);
            Ok(())
        })?;
        Ok(vec![
            (SEQ_CLASS, vec![(ITERATE_HOOK.to_string(), iterate)]),
            (STATE_CLASS, vec![(NEXT_HOOK.to_string(), next), (CLOSE_HOOK.to_string(), close)]),
        ])
    }

    /// `(a, b)`: whether the values are equal, by the equality of their class when they are objects.
    pub(super) fn equality_function(&mut self) -> Result<FuncId, String> {
        let slot = self.object_slot("Equals", 1)?;
        self.synth("$eq", 2, |tx| {
            let (r, tg, k, f, w) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(3));
            let (a_nil, plain, end, b_nil) = (tx.label(), tx.label(), tx.label(), tx.label());
            tx.branch_nil(0, true, a_nil);
            tx.library(tg, I::TagOf, [0]);
            tx.int32(k, USER_TAG);
            tx.compare(f, Compare::Eq, tg, k);
            tx.branch(f, false, plain);
            tx.emit(Op::Method { dst: w, on: 0, name: Const::text(&slot) });
            tx.copy(w + 2, 1);
            tx.emit(Op::Call { callee: w, receiver: None, args: Args::run(w + 1, 2), results: Results::one(w) });
            tx.copy(r, w);
            tx.jump(end);
            tx.bind(plain);
            tx.library(r, I::RawEqual, [0, 1]);
            tx.convert(r, r, abi::INT32, Narrow::Wrap);
            tx.jump(end);
            tx.bind(a_nil);
            tx.int32(r, 0);
            tx.branch_nil(1, false, b_nil);
            tx.int32(r, 1);
            tx.bind(b_nil);
            tx.bind(end);
            tx.give(r);
            Ok(())
        })
    }

    /// `(a)`: the hash code of a value, by the class of an object.
    pub(super) fn hash_function(&mut self) -> Result<FuncId, String> {
        let slot = self.object_slot("GetHashCode", 0)?;
        self.synth("$hash", 1, |tx| {
            let (r, tg, k, f, w) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(2));
            let (plain, end) = (tx.label(), tx.label());
            tx.int32(r, 0);
            tx.branch_nil(0, true, end);
            tx.library(tg, I::TagOf, [0]);
            tx.int32(k, USER_TAG);
            tx.compare(f, Compare::Eq, tg, k);
            tx.branch(f, false, plain);
            tx.emit(Op::Method { dst: w, on: 0, name: Const::text(&slot) });
            tx.emit(Op::Call { callee: w, receiver: None, args: Args::one(w + 1), results: Results::one(w) });
            tx.copy(r, w);
            tx.jump(end);
            tx.bind(plain);
            tx.library(r, I::Hash, [0]);
            tx.convert(r, r, abi::INT32, Narrow::Wrap);
            tx.bind(end);
            tx.give(r);
            Ok(())
        })
    }

    /// The slot name under which classes answer a virtual member of `System.Object`.
    fn object_slot(&mut self, name: &str, params: usize) -> Result<String, String> {
        let obj = self.rt.ts.known_type("System.Object")?;
        let decl = self.rt.ts.method_named(obj, name, params).ok_or_else(|| format!("System.Object.{name} is missing"))?;
        self.decls.insert(decl);
        Ok(self.slot(decl))
    }

    /// `(a, b)`: -1, 0 or 1 by the default order of values of any type the library orders itself.
    /// The slot of `IComparable.CompareTo`, when the program can reach it.
    fn comparable_slot(&mut self) -> Result<Option<String>, String> {
        let Ok(iface) = self.rt.ts.known_type("System.IComparable") else { return Ok(None) };
        let Some(decl) = self.rt.ts.method_named(iface, "CompareTo", 1) else { return Ok(None) };
        self.decls.insert(decl);
        Ok(Some(self.slot(decl)))
    }

    pub(super) fn dynamic_order_function(&mut self) -> Result<FuncId, String> {
        let slot = self.comparable_slot()?;
        self.synth("$cmp.dynamic", 2, |tx| {
            let (r, tg, k, f, w) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(3));
            let (numeric, end, plain) = (tx.label(), tx.label(), tx.label());
            tx.library(tg, I::TagOf, [0]);
            if let Some(slot) = &slot {
                tx.int32(k, USER_TAG);
                tx.compare(f, Compare::Eq, tg, k);
                tx.branch(f, false, plain);
                tx.emit(Op::Method { dst: w, on: 0, name: Const::text(slot) });
                tx.copy(w + 2, 1);
                tx.emit(Op::Call { callee: w, receiver: None, args: Args::run(w + 1, 2), results: Results::one(w) });
                tx.copy(r, w);
                tx.jump(end);
                tx.bind(plain);
            }
            tx.int32(k, (abi::REF + 1 + u32::from(abi::ON_TEXT)) as i32);
            tx.compare(f, Compare::Eq, tg, k);
            tx.branch(f, false, numeric);
            tx.library(r, I::TextCompare, [0, 1]);
            tx.convert(r, r, abi::INT32, Narrow::Wrap);
            tx.jump(end);
            tx.bind(numeric);
            tx.sign_compare(r, 0, 1);
            tx.bind(end);
            tx.give(r);
            Ok(())
        })
    }
}

/// The member of a comparer that has a default implementation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Order {
    Equals,
    Hash,
    Compare,
}

impl<'g, 'r> Tx<'g, 'r> {
    pub(super) fn closure(&mut self, dst: usize, key: FuncId) {
        self.emit(Op::Closure { dst, function: key, captures: vec![] });
    }

    pub(super) fn give(&mut self, reg: usize) {
        self.emit(Op::Return { values: Args::one(reg) });
    }

    pub(super) fn list_of(&mut self, dst: usize, regs: &[usize]) {
        let p = self.tmp(regs.len().max(1));
        for (i, r) in regs.iter().enumerate() { self.copy(p + i, *r); }
        self.emit(Op::New { dst, kind: abi::LIST, items: run(p, regs.len()) });
    }

    pub(super) fn element(&mut self, dst: usize, list: usize, at: i32) {
        let k = self.tmp(1);
        self.int32(k, at);
        self.emit(Op::GetIndex { dst, on: list, key: k });
    }

    pub(super) fn call1(&mut self, dst: usize, f: usize, a: usize) {
        self.call_value(f, &[a], Some(dst));
    }

    pub(super) fn call2(&mut self, dst: usize, f: usize, a: usize, b: usize) {
        self.call_value(f, &[a, b], Some(dst));
    }

    /// `R(dst)` = -1, 0 or 1 by the order of two numbers.
    pub(super) fn sign_compare(&mut self, dst: usize, a: usize, b: usize) {
        let (g, l) = (self.tmp(1), self.tmp(1));
        self.compare(g, Compare::Gt, a, b);
        self.convert(g, g, abi::INT32, Narrow::Wrap);
        self.compare(l, Compare::Lt, a, b);
        self.convert(l, l, abi::INT32, Narrow::Wrap);
        self.binary(dst, Arith::Sub, g, l);
    }

    /// `R(dst)` = a fresh iterator over any enumerable: dictionaries yield their entries, text its characters.
    pub(super) fn open_iter(&mut self, dst: usize, src: usize) {
        let (p, tg, k, f) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
        let (not_text, not_map) = (self.label(), self.label());
        self.copy(p, src);
        self.library(tg, I::TagOf, [src]);
        self.int32(k, (abi::REF + 1 + u32::from(abi::ON_TEXT)) as i32);
        self.compare(f, Compare::Eq, tg, k);
        self.branch(f, false, not_text);
        self.text_to_array(p, src);
        self.bind(not_text);
        self.int32(k, (abi::REF + 1 + u32::from(abi::ON_MAP)) as i32);
        self.compare(f, Compare::Eq, tg, k);
        self.branch(f, false, not_map);
        self.map_items(p, src);
        self.bind(not_map);
        self.enumeration_order(p);
        self.library(dst, I::Iterator, [p]);
    }

    /// `R(dst)` = what iterating the map in `R(src)` yields: its entries, or the groups of a lookup.
    pub(super) fn map_items(&mut self, dst: usize, src: usize) {
        let (name, want, c, entries, done) = (self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
        self.library(name, I::ClassName, [src]);
        self.constant(want, Const::text(LOOKUP_NAME));
        self.compare(c, Compare::Eq, name, want);
        self.branch(c, false, entries);
        self.library(dst, I::MapValues, [src]);
        self.jump(done);
        self.bind(entries);
        self.library(dst, I::MapEntries, [src]);
        self.bind(done);
    }

    /// `R(v)` = the next element of the iterator `R(it)`. Branches to `end` when there is none.
    pub(super) fn next_item(&mut self, v: usize, it: usize, end: Label) {
        let (p, tg, hole, c) = (self.tmp(2), self.tmp(1), self.tmp(1), self.tmp(1));
        self.copy(p, it);
        self.constant(p + 1, Const::Hole);
        self.library(v, I::Next, [p, p + 1]);
        self.library(tg, I::TagOf, [v]);
        self.int32(hole, abi::HOLE as i32);
        self.compare(c, Compare::Eq, tg, hole);
        self.branch(c, true, end);
    }

    /// Runs `body` for every element of the iterator `R(it)`, with the element in `R(v)`. The body may jump to the label to stop.
    pub(super) fn each(&mut self, it: usize, v: usize, body: impl FnOnce(&mut Self, Label)) {
        let (top, end) = (self.label(), self.label());
        self.bind(top);
        self.next_item(v, it, end);
        body(self, end);
        self.jump(top);
        self.bind(end);
        self.close_iter(it);
    }

    /// Abandons the iterator in `R(it)`: a user iterator runs its disposal, a query closes its sources.
    pub(super) fn close_iter(&mut self, it: usize) {
        self.emit(Op::CloseIterator { iterator: it, result: None });
    }

    /// Throws a new exception of a library class.
    pub(super) fn throw_new(&mut self, class: &str, message: &str) {
        let (c, e, m) = (self.tmp(1), self.tmp(1), self.tmp(1));
        self.get_global(c, class);
        self.emit(Op::NewObject { dst: e, kind: abi::OBJECT, proto: c });
        self.constant(m, Const::text(message));
        self.set_field(e, "message", m);
        self.emit(Op::Throw { value: e, keeps_frames: false });
    }

    /// `R(dst)` = a lazy query that makes its iterator with `maker` from the argument registers.
    fn lazy(&mut self, dst: usize, maker: FuncId, args: &[usize]) {
        let (cls, obj, m, x) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
        self.g.linq = true;
        self.list_of(x, args);
        self.get_global(cls, SEQ_CLASS);
        self.emit(Op::NewObject { dst: obj, kind: abi::OBJECT, proto: cls });
        self.closure(m, maker);
        self.set_field(obj, MAKER, m);
        self.set_field(obj, ARGS, x);
        self.copy(dst, obj);
    }

    /// `R(dst)` = iteration state for `step`, with named fields.
    fn state(&mut self, dst: usize, step: FuncId, fields: &[(&str, usize)]) {
        let (cls, obj, s) = (self.tmp(1), self.tmp(1), self.tmp(1));
        self.g.linq = true;
        self.get_global(cls, STATE_CLASS);
        self.emit(Op::NewObject { dst: obj, kind: abi::OBJECT, proto: cls });
        self.closure(s, step);
        self.set_field(obj, STEP, s);
        for &(name, reg) in fields { self.set_field(obj, name, reg); }
        self.copy(dst, obj);
    }

    /// A maker: it receives the query in register 0 and its argument list in the register it passes on.
    fn maker(&mut self, name: &str, build: impl FnOnce(&mut Tx<'_, 'r>, usize) -> Result<(), String>) -> Result<FuncId, String> {
        self.g.synth(name, 1, |tx| {
            let x = tx.tmp(1);
            tx.get_field(x, 0, ARGS);
            build(tx, x)
        })
    }

    /// A step: it receives the iteration state in register 0, returns the next element and ends at the label.
    fn step_fn(&mut self, name: &str, build: impl FnOnce(&mut Tx<'_, 'r>, Label) -> Result<(), String>) -> Result<FuncId, String> {
        self.g.synth(name, 1, |tx| {
            let stop = tx.label();
            build(tx, stop)?;
            tx.bind(stop);
            tx.fail(abi::STOPPED);
            Ok(())
        })
    }

    fn field0(&mut self, dst: usize, name: &str) {
        self.get_field(dst, 0, name);
    }

    /// `R(a0)` = the elements `R(src)` selected by `R(f)` as a lazy query.
    fn select_maker(&mut self, filter: bool) -> Result<FuncId, String> {
        let (name, id) = if filter { ("$linq.where", I::Filter) } else { ("$linq.select", I::Map) };
        self.maker(name, move |tx, x| {
            let (src, f, it, p, r) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(2), tx.tmp(1));
            tx.element(src, x, 0);
            tx.element(f, x, 1);
            tx.open_iter(it, src);
            tx.copy(p, f);
            tx.copy(p + 1, it);
            tx.library(r, id, [p, p + 1]);
            tx.give(r);
            Ok(())
        })
    }

}

impl<'g, 'r> Tx<'g, 'r> {
    fn indexed_select_maker(&mut self) -> Result<FuncId, String> {
        let step = self.step_fn("$linq.select_i.step", |tx, stop| {
            let (it, f, i, v, r, one) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.field0(it, "a");
            tx.field0(f, "f");
            tx.field0(i, "i");
            tx.next_item(v, it, stop);
            tx.call2(r, f, v, i);
            tx.int32(one, 1);
            tx.binary(one, Arith::Add, i, one);
            tx.set_field(0, "i", one);
            tx.give(r);
            Ok(())
        })?;
        self.maker("$linq.select_i", move |tx, x| {
            let (src, f, it, i, r) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.element(src, x, 0);
            tx.element(f, x, 1);
            tx.open_iter(it, src);
            tx.int32(i, 0);
            tx.state(r, step, &[("a", it), ("f", f), ("i", i)]);
            tx.give(r);
            Ok(())
        })
    }

    fn indexed_where_maker(&mut self) -> Result<FuncId, String> {
        let step = self.step_fn("$linq.where_i.step", |tx, stop| {
            let (it, f, i, v, r, one, top) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.label());
            tx.field0(it, "a");
            tx.field0(f, "f");
            tx.bind(top);
            tx.field0(i, "i");
            tx.next_item(v, it, stop);
            tx.call2(r, f, v, i);
            tx.int32(one, 1);
            tx.binary(one, Arith::Add, i, one);
            tx.set_field(0, "i", one);
            tx.branch(r, false, top);
            tx.give(v);
            Ok(())
        })?;
        self.maker("$linq.where_i", move |tx, x| {
            let (src, f, it, i, r) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.element(src, x, 0);
            tx.element(f, x, 1);
            tx.open_iter(it, src);
            tx.int32(i, 0);
            tx.state(r, step, &[("a", it), ("f", f), ("i", i)]);
            tx.give(r);
            Ok(())
        })
    }

    fn range_maker(&mut self) -> Result<FuncId, String> {
        let step = self.step_fn("$linq.range.step", |tx, stop| {
            let (i, e, c, one, next) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.field0(i, "i");
            tx.field0(e, "e");
            tx.compare(c, Compare::Ge, i, e);
            tx.branch(c, true, stop);
            tx.int32(one, 1);
            tx.binary(next, Arith::Add, i, one);
            tx.set_field(0, "i", next);
            tx.give(i);
            Ok(())
        })?;
        self.maker("$linq.range", move |tx, x| {
            let (s, c, e, r) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.element(s, x, 0);
            tx.element(c, x, 1);
            tx.binary(e, Arith::Add, s, c);
            tx.state(r, step, &[("i", s), ("e", e)]);
            tx.give(r);
            Ok(())
        })
    }

    fn repeat_maker(&mut self) -> Result<FuncId, String> {
        let step = self.step_fn("$linq.repeat.step", |tx, stop| {
            let (v, n, z, c, one, next) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.field0(n, "n");
            tx.int32(z, 0);
            tx.compare(c, Compare::Le, n, z);
            tx.branch(c, true, stop);
            tx.int32(one, 1);
            tx.binary(next, Arith::Sub, n, one);
            tx.set_field(0, "n", next);
            tx.field0(v, "v");
            tx.give(v);
            Ok(())
        })?;
        self.maker("$linq.repeat", move |tx, x| {
            let (v, n, r) = (tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.element(v, x, 0);
            tx.element(n, x, 1);
            tx.state(r, step, &[("v", v), ("n", n)]);
            tx.give(r);
            Ok(())
        })
    }

    fn take_maker(&mut self) -> Result<FuncId, String> {
        let step = self.step_fn("$linq.take.step", |tx, stop| {
            let (it, n, z, c, one, next, v) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.field0(n, "n");
            tx.int32(z, 0);
            tx.compare(c, Compare::Le, n, z);
            let fin = tx.label();
            tx.branch(c, true, fin);
            tx.int32(one, 1);
            tx.binary(next, Arith::Sub, n, one);
            tx.set_field(0, "n", next);
            tx.field0(it, "a");
            tx.next_item(v, it, stop);
            tx.give(v);
            tx.bind(fin);
            tx.field0(it, "a");
            tx.close_iter(it);
            tx.jump(stop);
            Ok(())
        })?;
        self.maker("$linq.take", move |tx, x| {
            let (src, n, it, r) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.element(src, x, 0);
            tx.element(n, x, 1);
            tx.open_iter(it, src);
            tx.state(r, step, &[("a", it), ("n", n)]);
            tx.give(r);
            Ok(())
        })
    }

    fn skip_maker(&mut self) -> Result<FuncId, String> {
        self.maker("$linq.skip", |tx, x| {
            let (src, n, it, i, c, v, one) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            let (top, done) = (tx.label(), tx.label());
            tx.element(src, x, 0);
            tx.element(n, x, 1);
            tx.open_iter(it, src);
            tx.int32(i, 0);
            tx.bind(top);
            tx.compare(c, Compare::Lt, i, n);
            tx.branch(c, false, done);
            tx.next_item(v, it, done);
            tx.int32(one, 1);
            tx.binary(i, Arith::Add, i, one);
            tx.jump(top);
            tx.bind(done);
            tx.give(it);
            Ok(())
        })
    }

    fn take_while_maker(&mut self) -> Result<FuncId, String> {
        let step = self.step_fn("$linq.take_while.step", |tx, stop| {
            let (it, f, v, r) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.field0(it, "a");
            tx.field0(f, "f");
            tx.next_item(v, it, stop);
            tx.call1(r, f, v);
            let fin = tx.label();
            tx.branch(r, false, fin);
            tx.give(v);
            tx.bind(fin);
            tx.close_iter(it);
            tx.jump(stop);
            Ok(())
        })?;
        self.maker("$linq.take_while", move |tx, x| {
            let (src, f, it, r) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.element(src, x, 0);
            tx.element(f, x, 1);
            tx.open_iter(it, src);
            tx.state(r, step, &[("a", it), ("f", f)]);
            tx.give(r);
            Ok(())
        })
    }

    fn skip_while_maker(&mut self) -> Result<FuncId, String> {
        let step = self.step_fn("$linq.skip_while.step", |tx, stop| {
            let (it, f, d, v, r, one) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            let (top, out) = (tx.label(), tx.label());
            tx.field0(it, "a");
            tx.field0(f, "f");
            tx.bind(top);
            tx.next_item(v, it, stop);
            tx.field0(d, "d");
            tx.branch(d, true, out);
            tx.call1(r, f, v);
            tx.branch(r, true, top);
            tx.int32(one, 1);
            tx.set_field(0, "d", one);
            tx.bind(out);
            tx.give(v);
            Ok(())
        })?;
        self.maker("$linq.skip_while", move |tx, x| {
            let (src, f, it, d, r) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.element(src, x, 0);
            tx.element(f, x, 1);
            tx.open_iter(it, src);
            tx.int32(d, 0);
            tx.state(r, step, &[("a", it), ("f", f), ("d", d)]);
            tx.give(r);
            Ok(())
        })
    }

    fn concat_maker(&mut self) -> Result<FuncId, String> {
        let step = self.step_fn("$linq.concat.step", |tx, stop| {
            let (it, p, v, one) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            let (second, first_done) = (tx.label(), tx.label());
            tx.field0(p, "p");
            tx.branch(p, true, second);
            tx.field0(it, "a");
            tx.next_item(v, it, first_done);
            tx.give(v);
            tx.bind(first_done);
            tx.int32(one, 1);
            tx.set_field(0, "p", one);
            tx.bind(second);
            tx.field0(it, "b");
            tx.next_item(v, it, stop);
            tx.give(v);
            Ok(())
        })?;
        self.maker("$linq.concat", move |tx, x| {
            let (a, b, ia, ib, p, r) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.element(a, x, 0);
            tx.element(b, x, 1);
            tx.open_iter(ia, a);
            tx.open_iter(ib, b);
            tx.int32(p, 0);
            tx.state(r, step, &[("a", ia), ("b", ib), ("p", p)]);
            tx.give(r);
            Ok(())
        })
    }

    fn zip_maker(&mut self) -> Result<FuncId, String> {
        self.maker("$linq.zip", |tx, x| {
            let (a, b, f, p, r) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(3), tx.tmp(1));
            tx.element(a, x, 0);
            tx.element(b, x, 1);
            tx.element(f, x, 2);
            tx.copy(p, f);
            tx.open_iter(p + 1, a);
            tx.open_iter(p + 2, b);
            tx.library(r, I::Map, [p, p + 1, p + 2]);
            tx.give(r);
            Ok(())
        })
    }

    fn select_many_maker(&mut self) -> Result<FuncId, String> {
        let step = self.step_fn("$linq.select_many.step", |tx, stop| {
            let (inner, v, g, cur, r, u, f, it, a) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            let (top, outer, drained, plain) = (tx.label(), tx.label(), tx.label(), tx.label());
            tx.bind(top);
            tx.field0(inner, "n");
            tx.branch_nil(inner, true, outer);
            tx.next_item(v, inner, drained);
            tx.field0(g, "g");
            tx.branch_nil(g, true, plain);
            tx.field0(cur, "c");
            tx.call2(r, g, cur, v);
            tx.give(r);
            tx.bind(plain);
            tx.give(v);
            tx.bind(drained);
            tx.constant(inner, Const::Nil);
            tx.set_field(0, "n", inner);
            tx.bind(outer);
            tx.field0(a, "a");
            tx.next_item(u, a, stop);
            tx.field0(f, "f");
            tx.call1(r, f, u);
            tx.open_iter(it, r);
            tx.set_field(0, "n", it);
            tx.set_field(0, "c", u);
            tx.jump(top);
            Ok(())
        })?;
        self.maker("$linq.select_many", move |tx, x| {
            let (src, f, g, it, n, r, c) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            let (has, done) = (tx.label(), tx.label());
            tx.element(src, x, 0);
            tx.element(f, x, 1);
            tx.int32(c, 3);
            tx.emit(Op::Length { dst: n, src: x });
            tx.compare(r, Compare::Ge, n, c);
            tx.branch(r, true, has);
            tx.constant(g, Const::Nil);
            tx.jump(done);
            tx.bind(has);
            tx.element(g, x, 2);
            tx.bind(done);
            tx.open_iter(it, src);
            tx.constant(n, Const::Nil);
            tx.constant(c, Const::Nil);
            tx.state(r, step, &[("a", it), ("f", f), ("g", g), ("n", n), ("c", c)]);
            tx.give(r);
            Ok(())
        })
    }

    fn zip_pair_maker(&mut self, tuple: TypeId) -> Result<FuncId, String> {
        let name = format!("$linq.zip_pair.{}", tuple.0);
        self.maker(&name, move |tx, x| {
            let (a, b, ia, ib, va, vb, out, p, has, r, obj) =
                (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(2), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.element(a, x, 0);
            tx.element(b, x, 1);
            tx.open_iter(ia, a);
            tx.open_iter(ib, b);
            tx.emit(Op::New { dst: out, kind: abi::LIST, items: vec![] });
            let fields = tx.instance_fields(tuple);
            let (top, end) = (tx.label(), tx.label());
            tx.bind(top);
            tx.next_item(va, ia, end);
            tx.next_item(vb, ib, end);
            tx.new_struct(obj, tuple)?;
            for (f, v) in fields.iter().zip([va, vb]) {
                let n = tx.field_name(*f);
                tx.set_field(obj, &n, v);
            }
            tx.copy(p, out);
            tx.copy(p + 1, obj);
            tx.library(has, I::ListPush, [p, p + 1]);
            tx.jump(top);
            tx.bind(end);
            tx.close_iter(ia);
            tx.close_iter(ib);
            tx.library(r, I::Iterator, [out]);
            tx.give(r);
            Ok(())
        })
    }

    fn indexed_while_maker(&mut self, take: bool) -> Result<FuncId, String> {
        let name = if take { "$linq.take_while_i" } else { "$linq.skip_while_i" };
        self.maker(name, move |tx, x| {
            let (src, f, it, v, out, p, has, r, i, one, c, skipping) =
                (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(2), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.element(src, x, 0);
            tx.element(f, x, 1);
            tx.open_iter(it, src);
            tx.emit(Op::New { dst: out, kind: abi::LIST, items: vec![] });
            tx.int32(i, 0);
            tx.int32(one, 1);
            tx.int32(skipping, 1);
            tx.each(it, v, |tx, end| {
                let (keep, next) = (tx.label(), tx.label());
                if take {
                    tx.call2(c, f, v, i);
                    tx.branch(c, false, end);
                    tx.jump(keep);
                } else {
                    tx.branch(skipping, false, keep);
                    tx.call2(c, f, v, i);
                    tx.branch(c, true, next);
                    tx.int32(skipping, 0);
                }
                tx.bind(keep);
                tx.copy(p, out);
                tx.copy(p + 1, v);
                tx.library(has, I::ListPush, [p, p + 1]);
                tx.bind(next);
                tx.binary(i, Arith::Add, i, one);
            });
            tx.library(r, I::Iterator, [out]);
            tx.give(r);
            Ok(())
        })
    }

    fn indexed_select_many_maker(&mut self, result: bool) -> Result<FuncId, String> {
        let name = if result { "$linq.select_many_i.result" } else { "$linq.select_many_i" };
        self.maker(name, move |tx, x| {
            let (src, f, rf, it, v, inner, iv, out, p, has, r, i, one, got, res) =
                (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(2), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.element(src, x, 0);
            tx.element(f, x, 1);
            if result { tx.element(rf, x, 2); }
            tx.open_iter(it, src);
            tx.emit(Op::New { dst: out, kind: abi::LIST, items: vec![] });
            tx.int32(i, 0);
            tx.int32(one, 1);
            tx.each(it, v, |tx, _| {
                tx.call2(got, f, v, i);
                tx.open_iter(inner, got);
                tx.each(inner, iv, |tx, _| {
                    if result { tx.call2(res, rf, v, iv); } else { tx.copy(res, iv); }
                    tx.copy(p, out);
                    tx.copy(p + 1, res);
                    tx.library(has, I::ListPush, [p, p + 1]);
                });
                tx.binary(i, Arith::Add, i, one);
            });
            tx.library(r, I::Iterator, [out]);
            tx.give(r);
            Ok(())
        })
    }

    fn index_pair_maker(&mut self, tuple: TypeId) -> Result<FuncId, String> {
        let name = format!("$linq.index_pair.{}", tuple.0);
        self.maker(&name, move |tx, x| {
            let (src, it, v, out, p, has, r, obj, i, one) =
                (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(2), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.element(src, x, 0);
            tx.open_iter(it, src);
            tx.emit(Op::New { dst: out, kind: abi::LIST, items: vec![] });
            tx.int32(i, 0);
            tx.int32(one, 1);
            let fields = tx.instance_fields(tuple);
            let mut failure = None;
            tx.each(it, v, |tx, _| {
                if let Err(e) = tx.new_struct(obj, tuple) { failure = Some(e); }
                for (f, value) in fields.iter().zip([i, v]) {
                    let n = tx.field_name(*f);
                    tx.set_field(obj, &n, value);
                }
                tx.copy(p, out);
                tx.copy(p + 1, obj);
                tx.library(has, I::ListPush, [p, p + 1]);
                tx.binary(i, Arith::Add, i, one);
            });
            if let Some(e) = failure { return Err(e); }
            tx.library(r, I::Iterator, [out]);
            tx.give(r);
            Ok(())
        })
    }

    fn chunk_maker(&mut self) -> Result<FuncId, String> {
        self.maker("$linq.chunk", |tx, x| {
            let (src, size, it, v, cur, out, p, has, len, c, z, r) =
                (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(2), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.element(src, x, 0);
            tx.element(size, x, 1);
            tx.open_iter(it, src);
            tx.emit(Op::New { dst: out, kind: abi::LIST, items: vec![] });
            tx.emit(Op::New { dst: cur, kind: abi::LIST, items: vec![] });
            tx.each(it, v, |tx, _| {
                let skip = tx.label();
                tx.copy(p, cur);
                tx.copy(p + 1, v);
                tx.library(has, I::ListPush, [p, p + 1]);
                tx.library(len, I::Length, [cur]);
                tx.compare(c, Compare::Ge, len, size);
                tx.branch(c, false, skip);
                tx.copy(p, out);
                tx.copy(p + 1, cur);
                tx.library(has, I::ListPush, [p, p + 1]);
                tx.emit(Op::New { dst: cur, kind: abi::LIST, items: vec![] });
                tx.bind(skip);
            });
            let done = tx.label();
            tx.library(len, I::Length, [cur]);
            tx.int32(z, 0);
            tx.compare(c, Compare::Gt, len, z);
            tx.branch(c, false, done);
            tx.copy(p, out);
            tx.copy(p + 1, cur);
            tx.library(has, I::ListPush, [p, p + 1]);
            tx.bind(done);
            tx.library(r, I::Iterator, [out]);
            tx.give(r);
            Ok(())
        })
    }

    fn default_if_empty_maker(&mut self) -> Result<FuncId, String> {
        self.maker("$linq.default_if_empty", |tx, x| {
            let (src, fallback, it, l, len, z, c, p, has, r) =
                (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(2), tx.tmp(1), tx.tmp(1));
            tx.element(src, x, 0);
            tx.element(fallback, x, 1);
            tx.open_iter(it, src);
            tx.library(l, I::ListFrom, [it]);
            let full = tx.label();
            tx.library(len, I::Length, [l]);
            tx.int32(z, 0);
            tx.compare(c, Compare::Gt, len, z);
            tx.branch(c, true, full);
            tx.copy(p, l);
            tx.copy(p + 1, fallback);
            tx.library(has, I::ListPush, [p, p + 1]);
            tx.bind(full);
            tx.library(r, I::Iterator, [l]);
            tx.give(r);
            Ok(())
        })
    }

    fn of_type_maker(&mut self, t: TypeId) -> Result<FuncId, String> {
        let name = format!("$linq.of_type.{}", t.0);
        self.maker(&name, move |tx, x| {
            let (src, it, v, r, out, p, has, out_it) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(2), tx.tmp(1), tx.tmp(1));
            tx.element(src, x, 0);
            tx.open_iter(it, src);
            tx.emit(Op::New { dst: out, kind: abi::LIST, items: vec![] });
            let mut failure = None;
            tx.each(it, v, |tx, _| {
                let skip = tx.label();
                if let Err(e) = tx.type_test(r, v, t, false, 0) { failure = Some(e); }
                tx.branch_nil(r, true, skip);
                tx.copy(p, out);
                tx.copy(p + 1, r);
                tx.library(has, I::ListPush, [p, p + 1]);
                tx.bind(skip);
            });
            if let Some(e) = failure { return Err(e); }
            tx.library(out_it, I::Iterator, [out]);
            tx.give(out_it);
            Ok(())
        })
    }

    fn reverse_maker(&mut self) -> Result<FuncId, String> {
        self.maker("$linq.reverse", |tx, x| {
            let (src, it, l, r) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.element(src, x, 0);
            tx.open_iter(it, src);
            tx.library(l, I::ListFrom, [it]);
            tx.library(l, I::ListReversed, [l]);
            tx.library(r, I::Iterator, [l]);
            tx.give(r);
            Ok(())
        })
    }

    fn distinct_maker(&mut self) -> Result<FuncId, String> {
        let step = self.step_fn("$linq.distinct.step", |tx, stop| {
            let (it, seen, v, p, has) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(2), tx.tmp(1));
            let top = tx.label();
            tx.field0(it, "a");
            tx.field0(seen, "seen");
            tx.bind(top);
            tx.next_item(v, it, stop);
            tx.copy(p, seen);
            tx.copy(p + 1, v);
            tx.library(has, I::MapHas, [p, p + 1]);
            tx.branch(has, true, top);
            tx.library(has, I::SetAdd, [p, p + 1]);
            tx.give(v);
            Ok(())
        })?;
        self.maker("$linq.distinct", move |tx, x| {
            let (src, it, seen, r) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.element(src, x, 0);
            tx.open_iter(it, src);
            tx.emit(Op::New { dst: seen, kind: abi::SET, items: vec![] });
            let keying = tx.tmp(1);
            tx.element(keying, x, 1);
            tx.apply_keying(seen, keying);
            tx.state(r, step, &[("a", it), ("seen", seen)]);
            tx.give(r);
            Ok(())
        })
    }

    /// Set operations over two sources: 0 union, 1 intersection, 2 difference.
    fn set_maker(&mut self, which: u8) -> Result<FuncId, String> {
        let name = ["$linq.union", "$linq.intersect", "$linq.except"][usize::from(which)];
        self.maker(name, move |tx, x| {
            let (a, b, ia, ib, seen, other, out, v, p, has, r) =
                (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(2), tx.tmp(1), tx.tmp(1));
            tx.element(a, x, 0);
            tx.element(b, x, 1);
            tx.open_iter(ia, a);
            tx.open_iter(ib, b);
            let keying = tx.tmp(1);
            tx.element(keying, x, 2);
            tx.emit(Op::New { dst: seen, kind: abi::SET, items: vec![] });
            tx.apply_keying(seen, keying);
            tx.emit(Op::New { dst: out, kind: abi::LIST, items: vec![] });
            let add = |tx: &mut Tx<'_, 'r>, v: usize, p: usize, has: usize, seen: usize, out: usize| {
                tx.copy(p, seen);
                tx.copy(p + 1, v);
                tx.library(has, I::SetAdd, [p, p + 1]);
                tx.copy(p, out);
                tx.library(has, I::ListPush, [p, p + 1]);
            };
            if which == 0 {
                for it in [ia, ib] {
                    tx.each(it, v, |tx, _| {
                        let skip = tx.label();
                        tx.copy(p, seen);
                        tx.copy(p + 1, v);
                        tx.library(has, I::MapHas, [p, p + 1]);
                        tx.branch(has, true, skip);
                        add(tx, v, p, has, seen, out);
                        tx.bind(skip);
                    });
                }
            } else {
                tx.emit(Op::New { dst: other, kind: abi::SET, items: vec![] });
                tx.apply_keying(other, keying);
                tx.each(ib, v, |tx, _| {
                    tx.copy(p, other);
                    tx.copy(p + 1, v);
                    tx.library(has, I::SetInsert, [p, p + 1]);
                });
                tx.each(ia, v, |tx, _| {
                    let skip = tx.label();
                    tx.copy(p, seen);
                    tx.copy(p + 1, v);
                    tx.library(has, I::MapHas, [p, p + 1]);
                    tx.branch(has, true, skip);
                    tx.copy(p, other);
                    tx.library(has, I::MapHas, [p, p + 1]);
                    tx.branch(has, which == 2, skip);
                    add(tx, v, p, has, seen, out);
                    tx.bind(skip);
                });
            }
            tx.library(r, I::Iterator, [out]);
            tx.give(r);
            Ok(())
        })
    }

    /// `(self)`: the elements of a group.
    fn group_maker(&mut self) -> Result<FuncId, String> {
        self.maker("$linq.group", |tx, x| {
            let r = tx.tmp(1);
            tx.library(r, I::Iterator, [x]);
            tx.give(r);
            Ok(())
        })
    }

    fn group_by_maker(&mut self, elements: bool, results: bool) -> Result<FuncId, String> {
        let group = self.group_maker()?;
        let name = format!("$linq.group_by.{}.{}", u8::from(elements), u8::from(results));
        self.maker(&name, move |tx, x| {
            let (src, kf, ef, rf, it, map, v, k, e, lst, p, has) =
                (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(3), tx.tmp(1));
            tx.element(src, x, 0);
            tx.element(kf, x, 1);
            if elements { tx.element(ef, x, 2); }
            if results { tx.element(rf, x, 2); }
            tx.open_iter(it, src);
            let keying = tx.tmp(1);
            tx.element(keying, x, 3);
            tx.emit(Op::New { dst: map, kind: abi::MAP, items: vec![] });
            tx.apply_keying(map, keying);
            tx.each(it, v, |tx, _| {
                let (have, push) = (tx.label(), tx.label());
                tx.call1(k, kf, v);
                if elements { tx.call1(e, ef, v); } else { tx.copy(e, v); }
                tx.copy(p, map);
                tx.copy(p + 1, k);
                tx.library(has, I::MapHas, [p, p + 1]);
                tx.branch(has, true, have);
                tx.emit(Op::New { dst: lst, kind: abi::LIST, items: vec![] });
                tx.copy(p + 2, lst);
                tx.library(has, I::MapSet, [p, p + 1, p + 2]);
                tx.jump(push);
                tx.bind(have);
                tx.library(lst, I::MapGet, [p, p + 1]);
                tx.bind(push);
                tx.copy(p, lst);
                tx.copy(p + 1, e);
                tx.library(has, I::ListPush, [p, p + 1]);
            });
            let (entries, eit, pair, out, g, grp, cls, gm, res) =
                (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.library(entries, I::MapEntries, [map]);
            tx.library(eit, I::Iterator, [entries]);
            tx.emit(Op::New { dst: out, kind: abi::LIST, items: vec![] });
            tx.each(eit, pair, |tx, _| {
                tx.element(k, pair, 0);
                tx.element(lst, pair, 1);
                tx.get_global(cls, SEQ_CLASS);
                tx.emit(Op::NewObject { dst: grp, kind: abi::OBJECT, proto: cls });
                tx.closure(gm, group);
                tx.set_field(grp, MAKER, gm);
                tx.set_field(grp, ARGS, lst);
                tx.set_field(grp, GROUP_KEY, k);
                if results {
                    tx.call2(res, rf, k, grp);
                    tx.copy(g, res);
                } else {
                    tx.copy(g, grp);
                }
                tx.copy(p, out);
                tx.copy(p + 1, g);
                tx.library(has, I::ListPush, [p, p + 1]);
            });
            let r = tx.tmp(1);
            tx.library(r, I::Iterator, [out]);
            tx.give(r);
            Ok(())
        })
    }

    /// Join (0) and group join (1): `(outer, inner, outer key, inner key, result)`.
    fn join_maker(&mut self, group: bool) -> Result<FuncId, String> {
        self.maker(if group { "$linq.group_join" } else { "$linq.join" }, move |tx, x| {
            let (o, i, okf, ikf, rf) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            let (io, ii, map, v, k, lst, p, has, out, u, res, r, li) =
                (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(3), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            for (n, reg) in [o, i, okf, ikf, rf].into_iter().enumerate() { tx.element(reg, x, n as i32); }
            tx.open_iter(io, o);
            tx.open_iter(ii, i);
            let keying = tx.tmp(1);
            tx.element(keying, x, 5);
            tx.emit(Op::New { dst: map, kind: abi::MAP, items: vec![] });
            tx.apply_keying(map, keying);
            tx.each(ii, v, |tx, _| {
                let (have, push) = (tx.label(), tx.label());
                tx.call1(k, ikf, v);
                tx.copy(p, map);
                tx.copy(p + 1, k);
                tx.library(has, I::MapHas, [p, p + 1]);
                tx.branch(has, true, have);
                tx.emit(Op::New { dst: lst, kind: abi::LIST, items: vec![] });
                tx.copy(p + 2, lst);
                tx.library(has, I::MapSet, [p, p + 1, p + 2]);
                tx.jump(push);
                tx.bind(have);
                tx.library(lst, I::MapGet, [p, p + 1]);
                tx.bind(push);
                tx.copy(p, lst);
                tx.copy(p + 1, v);
                tx.library(has, I::ListPush, [p, p + 1]);
            });
            tx.emit(Op::New { dst: out, kind: abi::LIST, items: vec![] });
            tx.each(io, u, |tx, _| {
                let (miss, done) = (tx.label(), tx.label());
                tx.call1(k, okf, u);
                tx.copy(p, map);
                tx.copy(p + 1, k);
                tx.library(has, I::MapHas, [p, p + 1]);
                tx.branch(has, false, miss);
                tx.library(lst, I::MapGet, [p, p + 1]);
                tx.jump(done);
                tx.bind(miss);
                tx.emit(Op::New { dst: lst, kind: abi::LIST, items: vec![] });
                tx.bind(done);
                if group {
                    tx.call2(res, rf, u, lst);
                    tx.copy(p, out);
                    tx.copy(p + 1, res);
                    tx.library(has, I::ListPush, [p, p + 1]);
                } else {
                    tx.library(li, I::Iterator, [lst]);
                    let w = tx.tmp(1);
                    tx.each(li, w, |tx, _| {
                        tx.call2(res, rf, u, w);
                        tx.copy(p, out);
                        tx.copy(p + 1, res);
                        tx.library(has, I::ListPush, [p, p + 1]);
                    });
                }
            });
            tx.library(r, I::Iterator, [out]);
            tx.give(r);
            Ok(())
        })
    }

    /// `(specs, a, b)`: the order of two elements by a list of `[key function, descending, comparison]`.
    fn order_compare_function(&mut self) -> Result<FuncId, String> {
        self.g.synth("$linq.order_compare", 3, |tx| {
            let (n, i, c, spec, kf, d, cf, ka, kb, r, one, z) =
                (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
            let (top, done, keep) = (tx.label(), tx.label(), tx.label());
            tx.emit(Op::Length { dst: n, src: 0 });
            tx.int32(i, 0);
            tx.int32(z, 0);
            tx.bind(top);
            tx.compare(c, Compare::Lt, i, n);
            tx.branch(c, false, done);
            tx.emit(Op::GetIndex { dst: spec, on: 0, key: i });
            tx.element(kf, spec, 0);
            tx.element(d, spec, 1);
            tx.element(cf, spec, 2);
            tx.call1(ka, kf, 1);
            tx.call1(kb, kf, 2);
            tx.call2(r, cf, ka, kb);
            tx.branch(d, false, keep);
            tx.binary(r, Arith::Sub, z, r);
            tx.bind(keep);
            let next = tx.label();
            tx.compare(c, Compare::Eq, r, z);
            tx.branch(c, true, next);
            tx.give(r);
            tx.bind(next);
            tx.int32(one, 1);
            tx.binary(i, Arith::Add, i, one);
            tx.jump(top);
            tx.bind(done);
            tx.int32(r, 0);
            tx.give(r);
            Ok(())
        })
    }

    /// `(source, specs)`: the elements in the order of the specs.
    fn ordered_maker(&mut self) -> Result<FuncId, String> {
        let compare = self.order_compare_function()?;
        self.maker("$linq.order", move |tx, x| {
            let (src, specs, it, items, f, p, sorted, r) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(2), tx.tmp(1), tx.tmp(1));
            tx.element(src, x, 0);
            tx.element(specs, x, 1);
            tx.open_iter(it, src);
            tx.library(items, I::ListFrom, [it]);
            tx.closure(p, compare);
            tx.copy(p + 1, specs);
            tx.library(f, I::Bind, [p, p + 1]);
            tx.copy(p, items);
            tx.copy(p + 1, f);
            tx.library(sorted, I::Sorted, [p, p + 1]);
            tx.library(r, I::Iterator, [sorted]);
            tx.give(r);
            Ok(())
        })
    }

    /// `R(dst)` = a query ordering `R(src)` after the specs in `R(specs)`.
    fn ordered(&mut self, dst: usize, src: usize, specs: usize) -> Result<(), String> {
        let key = self.ordered_maker()?;
        self.lazy(dst, key, &[src, specs]);
        Ok(())
    }

    /// `R(dst)` = a spec `[key function, descending, comparison]` for a key of type `t`.
    fn order_spec(&mut self, dst: usize, key_fn: usize, descending: bool, comparer: Option<usize>, t: TypeId) -> Result<(), String> {
        let (d, cf) = (self.tmp(1), self.tmp(1));
        self.int32(d, i32::from(descending));
        match comparer {
            Some(c) => self.comparer_function(cf, c, t)?,
            None => {
                let key = self.order_function(t)?;
                self.closure(cf, key);
            }
        }
        self.list_of(dst, &[key_fn, d, cf]);
        Ok(())
    }

    /// `R(dst)` = the comparison function of an `IComparer<T>` value: absent means the default order of `T`.
    pub(super) fn comparer_function(&mut self, dst: usize, comparer: usize, t: TypeId) -> Result<(), String> {
        let default = self.order_function(t)?;
        let iface = self.g.rt.ts.known_type("System.Collections.Generic.IComparer`1")?;
        let inst = self.g.rt.ts.instantiate_type(iface, &[t])?;
        let decl = self.g.rt.ts.method_named(inst, "Compare", 2).ok_or("IComparer<T>.Compare is missing")?;
        self.g.decls.insert(decl);
        let slot = self.g.slot(decl);
        let user = self.g.synth(&format!("$comparer.{slot}"), 3, |tx| {
            let w = tx.tmp(4);
            tx.emit(Op::Method { dst: w, on: 0, name: Const::text(&slot) });
            tx.copy(w + 2, 1);
            tx.copy(w + 3, 2);
            tx.emit(Op::Call { callee: w, receiver: None, args: Args::run(w + 1, 3), results: Results::one(w) });
            tx.give(w);
            Ok(())
        })?;
        let (end, user_l, tg, k, f, p) = (self.label(), self.label(), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(2));
        self.branch_nil(comparer, false, user_l);
        self.closure(dst, default);
        self.jump(end);
        self.bind(user_l);
        self.string_comparer_function(dst, comparer, end)?;
        let not_fn = self.label();
        self.library(tg, I::TagOf, [comparer]);
        self.int32(k, (abi::REF + 1 + u32::from(abi::ON_FUNCTION)) as i32);
        self.compare(f, Compare::Eq, tg, k);
        self.branch(f, false, not_fn);
        self.copy(dst, comparer);
        self.jump(end);
        self.bind(not_fn);
        self.closure(p, user);
        self.copy(p + 1, comparer);
        self.library(dst, I::Bind, [p, p + 1]);
        self.bind(end);
        Ok(())
    }

    /// A function `(a, b)` giving -1, 0 or 1 by the default order of values of type `t`.
    pub(super) fn order_function(&mut self, t: TypeId) -> Result<FuncId, String> {
        let rep = self.rep_of_type(t)?;
        let tname = self.g.rt.ts.ty(t).name.to_string();
        let is_text = tname == "System.String";
        let user = if is_text || !matches!(rep, Rep::Ref | Rep::Struct(_)) { None } else { Some(self.user_order(t, &tname)?) };
        let key = format!("$cmp.{tname}.{}", t.0);
        self.g.synth(&key, 2, |tx| {
            let r = tx.tmp(1);
            match user {
                Some(k) => tx.call_key(k, &[0, 1], Some(r)),
                None if is_text => {
                    tx.library(r, I::TextCompare, [0, 1]);
                    tx.convert(r, r, abi::INT32, Narrow::Wrap);
                }
                None => tx.sign_compare(r, 0, 1),
            }
            tx.give(r);
            Ok(())
        })
    }

    fn user_order(&mut self, t: TypeId, tname: &str) -> Result<FuncId, String> {
        self.g.rt.ts.ensure_dispatch(t)?;
        for (i, _) in self.g.rt.ts.ty(t).interface_map.clone() {
            if !self.g.rt.ts.ty(i).name.starts_with("System.IComparable") { continue; }
            let Some(decl) = self.g.rt.ts.method_named(i, "CompareTo", 1) else { continue };
            let Ok((target, _)) = self.g.rt.ts.resolve_virtual(t, decl) else { continue };
            let md = self.g.rt.ts.method(target);
            if md.is_abstract() || md.imp != MethodImpl::Il { continue; }
            return self.g.want(target);
        }
        if t == self.g.rt.ts.known_type("System.Object")? || self.g.rt.ts.ty(t).kind == crate::types::TypeKind::Interface {
            return self.g.dynamic_order_function();
        }
        Err(format!("the order of {tname}, which does not implement IComparable"))
    }

    /// Whether the elements of type `t` are held as plain numbers.
    pub(super) fn is_number(&mut self, t: Option<TypeId>, ret: Option<Rep>) -> Result<bool, String> {
        let rep = match (ret, t) {
            (Some(r), _) if !matches!(r, Rep::Ref | Rep::Struct(_) | Rep::Lib | Rep::Addr) => r,
            (_, Some(t)) => self.rep_of_type(t)?,
            (Some(r), None) => r,
            (None, None) => return Err("an element type that is not known".into()),
        };
        Ok(!matches!(rep, Rep::Ref | Rep::Struct(_) | Rep::Lib | Rep::Addr))
    }

    /// `R(dst)` = whether `R(v)` is greater (or less) than `R(best)` in the order of the element type.
    fn better(&mut self, dst: usize, v: usize, best: usize, greater: bool, order: Option<FuncId>) {
        match order {
            None => self.compare(dst, if greater { Compare::Gt } else { Compare::Lt }, v, best),
            Some(k) => {
                let (r, z) = (self.tmp(1), self.tmp(1));
                self.call_key(k, &[v, best], Some(r));
                self.int32(z, 0);
                self.compare(dst, if greater { Compare::Gt } else { Compare::Lt }, r, z);
            }
        }
    }

    /// `R(dst)` = the first or last element, with the failure for an empty or ambiguous sequence.
    fn element_of(&mut self, fw: &Fw, a0: usize, n: usize, which: &str) -> Result<(), String> {
        let predicate = n == 2;
        let (it, v, res, found, c, f) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
        let ret = fw.ret.unwrap_or(Rep::Ref);
        let or_default = which.ends_with("OrDefault");
        if predicate { self.copy(f, a0 + 1); }
        self.open_iter(it, a0);
        self.int32(found, 0);
        let done = self.label();
        let single = which.starts_with("Single");
        let last = which.starts_with("Last");
        let top = self.label();
        let end = self.label();
        self.bind(top);
        self.next_item(v, it, end);
        if predicate {
            self.call1(c, f, v);
            self.branch(c, false, top);
        }
        if single {
            let first = self.label();
            self.branch(found, false, first);
            let message = if predicate { "Sequence contains more than one matching element" } else { "Sequence contains more than one element" };
            self.throw_new("System.InvalidOperationException", message);
            self.bind(first);
        }
        self.copy(res, v);
        self.int32(found, 1);
        if !last && !single { self.jump(done); } else { self.jump(top); }
        self.bind(end);
        let have = self.label();
        self.branch(found, true, have);
        if or_default {
            self.default_of(res, fw, ret)?;
        } else {
            self.throw_new("System.InvalidOperationException", if predicate { NO_MATCH } else { NO_ELEMENTS });
        }
        self.bind(have);
        self.bind(done);
        self.close_iter(it);
        self.copy(a0, res);
        if ret.is_struct() { self.emit(Op::CopyValue { dst: a0, src: a0 }); }
        Ok(())
    }

    /// A register holding the keying of the comparer argument at parameter `at`, or NIL without one.
    fn keying_arg(&mut self, at: Option<usize>, a0: usize, t: Option<TypeId>) -> Result<usize, String> {
        let k = self.tmp(1);
        match at {
            Some(i) => self.comparer_keying(k, a0 + i, t.ok_or("a comparer without a key type")?)?,
            None => self.constant(k, Const::Nil),
        }
        Ok(k)
    }

    fn default_of(&mut self, dst: usize, fw: &Fw, ret: Rep) -> Result<(), String> {
        let _ = fw;
        self.default(dst, ret)
    }

    /// `Enumerable` members. Everything not listed here fails to compile with the member's name.
    pub fn linq_framework(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        if fw.owner != "System.Linq.Enumerable" { return Ok(false); }
        let name = fw.name.as_str();
        let ps: Vec<&str> = fw.params.iter().map(String::as_str).collect();
        let starts = |i: usize, p: &str| ps.get(i).is_some_and(|x| x.starts_with(p));
        let indexed = |i: usize| starts(i, "System.Func`3");
        let ordering = matches!(name, "OrderBy" | "OrderByDescending" | "ThenBy" | "ThenByDescending" | "Order" | "OrderDescending");
        let keyed_ok = matches!(name, "Distinct" | "Union" | "Intersect" | "Except" | "GroupBy" | "ToHashSet" | "ToDictionary" | "Contains" | "Join" | "GroupJoin" | "ToLookup" | "SequenceEqual" | "DistinctBy");
        let cmp_at = ps.iter().position(|p| p.contains("IEqualityComparer"));
        if !ordering && (ps.iter().any(|p| p.contains("IComparer")) || cmp_at.is_some() && !keyed_ok) {
            return Err(format!("Enumerable.{name} with a comparer"));
        }
        let elem_t = fw.targs.first().copied();
        let key_t = match name { "GroupBy" | "ToDictionary" | "ToLookup" | "DistinctBy" | "Join" | "GroupJoin" => fw.targs.get(if name == "Join" || name == "GroupJoin" { 2 } else { 1 }).copied(), _ => elem_t };
        if ps.iter().any(|p| *p == "System.Range" || *p == "System.Index") && !(name == "Take" && n == 2 && *ps.get(1).unwrap_or(&"") == "System.Range") {
            return Err(format!("Enumerable.{name} with a range"));
        }
        match (name, n) {
            ("Range", 2) => {
                let key = self.range_maker()?;
                self.lazy(a0, key, &[a0, a0 + 1]);
            }
            ("Repeat", 2) => {
                let key = self.repeat_maker()?;
                self.lazy(a0, key, &[a0, a0 + 1]);
            }
            ("Empty", 0) => {
                let key = self.maker("$linq.empty", |tx, _| {
                    let (l, r) = (tx.tmp(1), tx.tmp(1));
                    tx.emit(Op::New { dst: l, kind: abi::LIST, items: vec![] });
                    tx.library(r, I::Iterator, [l]);
                    tx.give(r);
                    Ok(())
                })?;
                self.lazy(a0, key, &[]);
            }
            ("Select", 2) | ("Where", 2) => {
                let filter = name == "Where";
                let key = if indexed(1) {
                    if filter { self.indexed_where_maker()? } else { self.indexed_select_maker()? }
                } else {
                    self.select_maker(filter)?
                };
                self.lazy(a0, key, &[a0, a0 + 1]);
            }
            ("DistinctBy", 2 | 3) => {
                let keying = self.keying_arg(cmp_at, a0, key_t)?;
                let (it, v, k, f, seen, out, p, has, fresh) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(2), self.tmp(1), self.tmp(1));
                self.copy(f, a0 + 1);
                self.open_iter(it, a0);
                self.emit(Op::New { dst: seen, kind: abi::SET, items: vec![] });
                self.apply_keying(seen, keying);
                self.emit(Op::New { dst: out, kind: abi::LIST, items: vec![] });
                self.each(it, v, |tx, _| {
                    let skip = tx.label();
                    tx.call1(k, f, v);
                    tx.copy(p, seen);
                    tx.copy(p + 1, k);
                    tx.library(fresh, I::SetInsert, [p, p + 1]);
                    tx.branch(fresh, false, skip);
                    tx.copy(p, out);
                    tx.copy(p + 1, v);
                    tx.library(has, I::ListPush, [p, p + 1]);
                    tx.bind(skip);
                });
                self.copy(a0, out);
            }
            ("SkipLast" | "TakeLast", 2) => {
                let (it, items, len, cut, zero, c, p) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(3));
                self.copy(cut, a0 + 1);
                self.open_iter(it, a0);
                self.library(items, I::ListFrom, [it]);
                self.library(len, I::Length, [items]);
                self.int32(zero, 0);
                self.binary(cut, Arith::Sub, len, cut);
                let ok = self.label();
                self.compare(c, Compare::Ge, cut, zero);
                self.branch(c, true, ok);
                self.copy(cut, zero);
                self.bind(ok);
                self.copy(p, items);
                if name == "SkipLast" {
                    self.copy(p + 1, zero);
                    self.copy(p + 2, cut);
                } else {
                    self.copy(p + 1, cut);
                    self.copy(p + 2, len);
                }
                self.library(a0, I::ListSlice, [p, p + 1, p + 2]);
            }
            ("Index", 1) => {
                let t = *fw.targs.first().ok_or("Index without an element type")?;
                let int = self.g.rt.ts.known_type("System.Int32")?;
                let pair = self.g.rt.ts.known_type("System.ValueTuple`2")?;
                let tuple = self.g.rt.ts.instantiate_type(pair, &[int, t])?;
                let key = self.index_pair_maker(tuple)?;
                self.lazy(a0, key, &[a0]);
            }
            ("Take", 2) if starts(1, "System.Range") => {
                let (it, items, len, r, ix, v, p, zero, f) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(3), self.tmp(1), self.tmp(1));
                let range_t = self.g.rt.ts.known_type("System.Range")?;
                let index_t = self.g.rt.ts.known_type("System.Index")?;
                let range_fields = self.instance_fields(range_t);
                let index_fields = self.instance_fields(index_t);
                let (&start_f, &end_f, &value_f) = (range_fields.first().ok_or("System.Range without fields")?, range_fields.get(1).ok_or("System.Range without fields")?, index_fields.first().ok_or("System.Index without fields")?);
                self.copy(r, a0 + 1);
                self.open_iter(it, a0);
                self.library(items, I::ListFrom, [it]);
                self.library(len, I::Length, [items]);
                self.copy(p, items);
                self.int32(zero, 0);
                for (slot, field) in [(1, start_f), (2, end_f)] {
                    let plain = self.label();
                    let name = self.field_name(field);
                    self.get_field(ix, r, &name);
                    let vname = self.field_name(value_f);
                    self.get_field(v, ix, &vname);
                    self.compare(f, Compare::Lt, v, zero);
                    self.branch(f, false, plain);
                    self.binary(v, Arith::Add, v, len);
                    self.binary(v, Arith::Add, v, Const::Int32(1));
                    self.bind(plain);
                    self.copy(p + slot, v);
                }
                self.library(a0, I::ListSlice, [p, p + 1, p + 2]);
            }
            ("Take", 2) => {
                let key = self.take_maker()?;
                self.lazy(a0, key, &[a0, a0 + 1]);
            }
            ("Skip", 2) => {
                let key = self.skip_maker()?;
                self.lazy(a0, key, &[a0, a0 + 1]);
            }
            ("TakeWhile" | "SkipWhile", 2) if !indexed(1) => {
                let key = if name == "TakeWhile" { self.take_while_maker()? } else { self.skip_while_maker()? };
                self.lazy(a0, key, &[a0, a0 + 1]);
            }
            ("Concat", 2) => {
                let key = self.concat_maker()?;
                self.lazy(a0, key, &[a0, a0 + 1]);
            }
            ("Append" | "Prepend", 2) => {
                let key = self.concat_maker()?;
                let tail = self.tmp(1);
                self.list_of(tail, &[a0 + 1]);
                if name == "Append" { self.lazy(a0, key, &[a0, tail]); } else { self.lazy(a0, key, &[tail, a0]); }
            }
            ("Zip", 3) => {
                let key = self.zip_maker()?;
                self.lazy(a0, key, &[a0, a0 + 1, a0 + 2]);
            }
            ("SelectMany", 2 | 3) if !indexed(1) => {
                let key = self.select_many_maker()?;
                let args: Vec<usize> = (0..n).map(|i| a0 + i).collect();
                self.lazy(a0, key, &args);
            }
            ("Cast" | "AsEnumerable", 1) => {}
            ("Reverse", 1) => {
                let key = self.reverse_maker()?;
                self.lazy(a0, key, &[a0]);
            }
            ("Distinct", 1 | 2) => {
                let keying = self.keying_arg(cmp_at, a0, key_t)?;
                let key = self.distinct_maker()?;
                self.lazy(a0, key, &[a0, keying]);
            }
            ("Union", 2 | 3) | ("Intersect", 2 | 3) | ("Except", 2 | 3) => {
                let which = match name { "Union" => 0, "Intersect" => 1, _ => 2 };
                let keying = self.keying_arg(cmp_at, a0, key_t)?;
                let key = self.set_maker(which)?;
                self.lazy(a0, key, &[a0, a0 + 1, keying]);
            }
            ("OrderBy" | "OrderByDescending", 2 | 3) => {
                let t = *fw.targs.get(1).ok_or("OrderBy without a key type")?;
                let (spec, specs) = (self.tmp(1), self.tmp(1));
                self.order_spec(spec, a0 + 1, name == "OrderByDescending", (n == 3).then_some(a0 + 2), t)?;
                self.list_of(specs, &[spec]);
                self.ordered(a0, a0, specs)?;
            }
            ("ThenBy" | "ThenByDescending", 2 | 3) => {
                let t = *fw.targs.get(1).ok_or("ThenBy without a key type")?;
                let (spec, x, src, old, specs, p, r) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(2), self.tmp(1));
                self.order_spec(spec, a0 + 1, name == "ThenByDescending", (n == 3).then_some(a0 + 2), t)?;
                self.get_field(x, a0, ARGS);
                self.element(src, x, 0);
                self.element(old, x, 1);
                self.library(specs, I::ListCopy, [old]);
                self.copy(p, specs);
                self.copy(p + 1, spec);
                self.library(r, I::ListPush, [p, p + 1]);
                self.ordered(a0, src, specs)?;
            }
            ("GroupBy", 2 | 3 | 4) if n - usize::from(cmp_at.is_some()) <= 3 => {
                let keying = self.keying_arg(cmp_at, a0, key_t)?;
                let extra = n - usize::from(cmp_at.is_some());
                let results = extra == 3 && starts(2, "System.Func`3");
                let elements = extra == 3 && !results;
                let key = self.group_by_maker(elements, results)?;
                let third = if extra == 3 { a0 + 2 } else { keying };
                self.lazy(a0, key, &[a0, a0 + 1, third, keying]);
            }
            ("Join", 5 | 6) | ("GroupJoin", 5 | 6) => {
                let keying = self.keying_arg(cmp_at, a0, key_t)?;
                let key = self.join_maker(name == "GroupJoin")?;
                self.lazy(a0, key, &[a0, a0 + 1, a0 + 2, a0 + 3, a0 + 4, keying]);
            }
            ("ToList" | "ToArray", 1) => {
                let it = self.tmp(1);
                self.open_iter(it, a0);
                self.library(a0, I::ListFrom, [it]);
            }
            ("ToHashSet", 1) => {
                let it = self.tmp(1);
                self.open_iter(it, a0);
                self.library(a0, I::SetFrom, [it]);
            }
            ("ToHashSet", 2) => {
                let (keying, it, set, v, p, has) = (self.keying_arg(cmp_at, a0, key_t)?, self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(2), self.tmp(1));
                self.open_iter(it, a0);
                self.emit(Op::New { dst: set, kind: abi::SET, items: vec![] });
                self.apply_keying(set, keying);
                self.each(it, v, |tx, _| {
                    tx.copy(p, set);
                    tx.copy(p + 1, v);
                    tx.library(has, I::SetInsert, [p, p + 1]);
                });
                self.copy(a0, set);
            }
            ("ToDictionary", 2 | 3 | 4) => {
                let keying = self.keying_arg(cmp_at, a0, key_t)?;
                let n = n - usize::from(cmp_at.is_some());
                let (it, map, v, k, e, p, has) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(3), self.tmp(1));
                let (kf, ef) = (self.tmp(1), self.tmp(1));
                self.copy(kf, a0 + 1);
                if n == 3 { self.copy(ef, a0 + 2); }
                self.open_iter(it, a0);
                self.emit(Op::New { dst: map, kind: abi::MAP, items: vec![] });
                self.apply_keying(map, keying);
                self.each(it, v, |tx, _| {
                    let fresh = tx.label();
                    tx.call1(k, kf, v);
                    if n == 3 { tx.call1(e, ef, v); } else { tx.copy(e, v); }
                    tx.copy(p, map);
                    tx.copy(p + 1, k);
                    tx.library(has, I::MapHas, [p, p + 1]);
                    tx.branch(has, false, fresh);
                    tx.throw_new("System.ArgumentException", "An item with the same key has already been added.");
                    tx.bind(fresh);
                    tx.copy(p + 2, e);
                    tx.library(has, I::MapSet, [p, p + 1, p + 2]);
                });
                self.copy(a0, map);
            }
            ("Order" | "OrderDescending", 1 | 2) => {
                let t = elem_t.ok_or("Order without an element type")?;
                let identity = self.g.synth("$identity", 1, |tx| { tx.give(0); Ok(()) })?;
                let (kf, spec, specs) = (self.tmp(1), self.tmp(1), self.tmp(1));
                self.closure(kf, identity);
                self.order_spec(spec, kf, name == "OrderDescending", (n == 2).then_some(a0 + 1), t)?;
                self.list_of(specs, &[spec]);
                self.ordered(a0, a0, specs)?;
            }
            ("MinBy" | "MaxBy", 2) => {
                let greater = name == "MaxBy";
                let kt = *fw.targs.get(1).ok_or("MinBy without a key type")?;
                let kr = self.rep_of_type(kt)?;
                let numeric = self.is_number(Some(kt), Some(kr))?;
                let order = if numeric { None } else { Some(self.order_function(kt)?) };
                let (it, v, best, best_key, have, f, k, c) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                self.int32(have, 0);
                self.constant(best, Const::Nil);
                self.constant(best_key, Const::Nil);
                self.copy(f, a0 + 1);
                self.open_iter(it, a0);
                self.each(it, v, |tx, _| {
                    let (first, next) = (tx.label(), tx.label());
                    tx.call1(k, f, v);
                    tx.branch(have, false, first);
                    tx.better(c, k, best_key, greater, order);
                    tx.branch(c, false, next);
                    tx.bind(first);
                    tx.copy(best, v);
                    tx.copy(best_key, k);
                    tx.int32(have, 1);
                    tx.bind(next);
                });
                let ok = self.label();
                self.branch(have, true, ok);
                if matches!(fw.ret, Some(Rep::Ref | Rep::Lib | Rep::Addr) | None) {
                    self.constant(best, Const::Nil);
                } else {
                    self.throw_new("System.InvalidOperationException", NO_ELEMENTS);
                }
                self.bind(ok);
                self.copy(a0, best);
            }
            ("Chunk", 2) => {
                let key = self.chunk_maker()?;
                self.lazy(a0, key, &[a0, a0 + 1]);
            }
            ("DefaultIfEmpty", 1 | 2) => {
                let fallback = self.tmp(1);
                if n == 2 {
                    self.copy(fallback, a0 + 1);
                } else {
                    let rep = self.rep_of_type(elem_t.ok_or("DefaultIfEmpty without an element type")?)?;
                    self.default(fallback, rep)?;
                }
                let key = self.default_if_empty_maker()?;
                self.lazy(a0, key, &[a0, fallback]);
            }
            ("OfType", 1) => {
                let t = elem_t.ok_or("OfType without a type")?;
                let key = self.of_type_maker(t)?;
                self.lazy(a0, key, &[a0]);
            }
            ("ToLookup", 2 | 3 | 4) => {
                let keying = self.keying_arg(cmp_at, a0, key_t)?;
                let mut grouped = fw.clone();
                grouped.name = "GroupBy".to_string();
                if !self.linq_framework(&grouped, a0, n)? { return Err("Enumerable.ToLookup over this GroupBy shape".to_string()); }
                let (it, group, map, p, k) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(3), self.tmp(1));
                self.open_iter(it, a0);
                self.emit(Op::New { dst: map, kind: abi::MAP, items: vec![] });
                self.apply_keying(map, keying);
                self.each(it, group, |tx, _| {
                    tx.copy(p, group);
                    tx.constant(p + 1, Const::text(GROUP_KEY));
                    tx.library(k, I::RawGet, [p, p + 1]);
                    tx.copy(p, map);
                    tx.copy(p + 1, k);
                    tx.copy(p + 2, group);
                    tx.library(k, I::MapSet, [p, p + 1, p + 2]);
                });
                self.name_table(map, Const::text(LOOKUP_NAME));
                self.copy(a0, map);
            }
            ("Zip", 2) => {
                let (a, b) = (*fw.targs.first().ok_or("Zip without types")?, *fw.targs.get(1).ok_or("Zip without types")?);
                let pair = self.g.rt.ts.known_type("System.ValueTuple`2")?;
                let tuple = self.g.rt.ts.instantiate_type(pair, &[a, b])?;
                let key = self.zip_pair_maker(tuple)?;
                self.lazy(a0, key, &[a0, a0 + 1]);
            }
            ("TakeWhile" | "SkipWhile", 2) => {
                let key = self.indexed_while_maker(name == "TakeWhile")?;
                self.lazy(a0, key, &[a0, a0 + 1]);
            }
            ("SelectMany", 2 | 3) => {
                let key = self.indexed_select_many_maker(n == 3)?;
                let args: Vec<usize> = (0..n).map(|i| a0 + i).collect();
                self.lazy(a0, key, &args);
            }
            ("Count" | "LongCount", 1 | 2) => {
                let (it, v, c, f, one, r) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                let wide = matches!(fw.ret, Some(Rep::I8));
                self.constant(c, if wide { Const::Int(0) } else { Const::Int32(0) });
                self.constant(one, if wide { Const::Int(1) } else { Const::Int32(1) });
                if n == 2 { self.copy(f, a0 + 1); }
                self.open_iter(it, a0);
                self.each(it, v, |tx, _| {
                    if n == 2 {
                        let skip = tx.label();
                        tx.call1(r, f, v);
                        tx.branch(r, false, skip);
                        tx.binary(c, Arith::Add, c, one);
                        tx.bind(skip);
                    } else {
                        tx.binary(c, Arith::Add, c, one);
                    }
                });
                self.copy(a0, c);
            }
            ("Sum", 1 | 2) | ("Average", 1 | 2) => {
                let average = name == "Average";
                let ret = fw.ret.ok_or("Enumerable.Sum without a result")?;
                if ps.iter().any(|p| p.contains("Nullable")) && ret == Rep::Ref {
                    let init = if average { Const::Num(0.0) } else if ps.iter().any(|p| p.contains("i8")) { Const::Int(0) } else if ps.iter().any(|p| p.contains("r8")) { Const::Num(0.0) } else if ps.iter().any(|p| p.contains("r4")) { Const::Float32(0.0) } else { Const::Int32(0) };
                    let (it, v, acc, f, x, cnt, one) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                    self.constant(acc, init);
                    self.int32(cnt, 0);
                    self.int32(one, 1);
                    if n == 2 { self.copy(f, a0 + 1); }
                    self.open_iter(it, a0);
                    self.each(it, v, |tx, _| {
                        let skip = tx.label();
                        if n == 2 { tx.call1(x, f, v); } else { tx.copy(x, v); }
                        tx.branch_nil(x, true, skip);
                        if average { tx.convert(x, x, abi::NUM, Narrow::Wrap); }
                        tx.binary(acc, Arith::Add, acc, x);
                        tx.binary(cnt, Arith::Add, cnt, one);
                        tx.bind(skip);
                    });
                    if average {
                        let (some, end) = (self.label(), self.label());
                        self.branch(cnt, true, some);
                        self.constant(acc, Const::Nil);
                        self.jump(end);
                        self.bind(some);
                        self.convert(cnt, cnt, abi::NUM, Narrow::Wrap);
                        self.binary(acc, Arith::Div, acc, cnt);
                        self.bind(end);
                    }
                    self.copy(a0, acc);
                    return Ok(true);
                }
                if matches!(ret, Rep::Ref | Rep::Struct(_) | Rep::Lib | Rep::Addr) { return Err(format!("Enumerable.{name} over a nullable or decimal result")); }
                let (it, v, acc, f, x, cnt, one) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                if average { self.constant(acc, Const::Num(0.0)); } else { self.constant(acc, Self::default_const(ret)); }
                self.int32(cnt, 0);
                self.int32(one, 1);
                if n == 2 { self.copy(f, a0 + 1); }
                self.open_iter(it, a0);
                self.each(it, v, |tx, _| {
                    if n == 2 { tx.call1(x, f, v); } else { tx.copy(x, v); }
                    if average { tx.convert(x, x, abi::NUM, Narrow::Wrap); }
                    tx.binary(acc, Arith::Add, acc, x);
                    tx.binary(cnt, Arith::Add, cnt, one);
                });
                if average {
                    let ok = self.label();
                    self.branch(cnt, true, ok);
                    self.throw_new("System.InvalidOperationException", NO_ELEMENTS);
                    self.bind(ok);
                    self.convert(cnt, cnt, abi::NUM, Narrow::Wrap);
                    self.binary(acc, Arith::Div, acc, cnt);
                    self.normalize(acc, ret);
                }
                self.copy(a0, acc);
            }
            ("Min" | "Max", 1 | 2) => {
                let greater = name == "Max";
                let elem = if n == 2 && fw.targs.len() >= 2 { fw.targs.get(1).copied() } else { fw.targs.first().copied() };
                let numeric = self.is_number(elem, fw.ret)?;
                let order = if numeric { None } else { Some(self.order_function(elem.ok_or("Enumerable.Min without an element type")?)?) };
                let (it, v, best, have, f, x, c) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                self.int32(have, 0);
                self.constant(best, Const::Nil);
                if n == 2 { self.copy(f, a0 + 1); }
                self.open_iter(it, a0);
                self.each(it, v, |tx, _| {
                    let (first, next) = (tx.label(), tx.label());
                    if n == 2 { tx.call1(x, f, v); } else { tx.copy(x, v); }
                    tx.branch(have, false, first);
                    tx.better(c, x, best, greater, order);
                    tx.branch(c, false, next);
                    tx.bind(first);
                    tx.copy(best, x);
                    tx.int32(have, 1);
                    tx.bind(next);
                });
                let ok = self.label();
                self.branch(have, true, ok);
                if numeric || matches!(fw.ret, Some(Rep::Struct(_))) {
                    self.throw_new("System.InvalidOperationException", NO_ELEMENTS);
                } else {
                    self.constant(best, Const::Nil);
                }
                self.bind(ok);
                self.copy(a0, best);
            }
            ("First" | "FirstOrDefault" | "Last" | "LastOrDefault" | "Single" | "SingleOrDefault", 1 | 2) => {
                self.element_of(fw, a0, n, name)?;
            }
            ("Any", 1 | 2) | ("All", 2) => {
                let all = name == "All";
                let (it, v, r, f, res) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                if n == 2 { self.copy(f, a0 + 1); }
                self.open_iter(it, a0);
                self.int32(res, i32::from(all));
                self.each(it, v, |tx, end| {
                    if n == 1 {
                        tx.int32(res, 1);
                        tx.jump(end);
                    } else {
                        tx.call1(r, f, v);
                        let skip = tx.label();
                        tx.branch(r, all, skip);
                        tx.int32(res, i32::from(!all));
                        tx.jump(end);
                        tx.bind(skip);
                    }
                });
                self.copy(a0, res);
            }
            ("Contains", 2 | 3) => {
                let eq = self.g.equality_function()?;
                let (it, v, r, x, res, eqf) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                let keying = self.keying_arg(cmp_at, a0, key_t)?;
                self.copy(x, a0 + 1);
                self.open_iter(it, a0);
                self.int32(res, 0);
                self.constant(eqf, Const::Nil);
                let plain = self.label();
                self.branch_nil(keying, true, plain);
                self.element(eqf, keying, 1);
                self.bind(plain);
                self.each(it, v, |tx, end| {
                    let (skip, user, tested) = (tx.label(), tx.label(), tx.label());
                    tx.branch_nil(eqf, false, user);
                    tx.call_key(eq, &[v, x], Some(r));
                    tx.jump(tested);
                    tx.bind(user);
                    tx.call_value(eqf, &[v, x], Some(r));
                    tx.bind(tested);
                    tx.branch(r, false, skip);
                    tx.int32(res, 1);
                    tx.jump(end);
                    tx.bind(skip);
                });
                self.copy(a0, res);
            }
            ("ElementAt" | "ElementAtOrDefault", 2) => {
                let or_default = name == "ElementAtOrDefault";
                let ret = fw.ret.unwrap_or(Rep::Ref);
                let (it, v, i, c, idx, one, res, found) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                self.copy(idx, a0 + 1);
                self.open_iter(it, a0);
                self.int32(i, 0);
                self.int32(one, 1);
                self.int32(found, 0);
                self.each(it, v, |tx, end| {
                    let skip = tx.label();
                    tx.compare(c, Compare::Eq, i, idx);
                    tx.branch(c, false, skip);
                    tx.copy(res, v);
                    tx.int32(found, 1);
                    tx.jump(end);
                    tx.bind(skip);
                    tx.binary(i, Arith::Add, i, one);
                });
                let have = self.label();
                self.branch(found, true, have);
                if or_default {
                    self.default(res, ret)?;
                } else {
                    self.throw_new("System.ArgumentOutOfRangeException", "Index was out of range. Must be non-negative and less than the size of the collection. (Parameter 'index')");
                }
                self.bind(have);
                self.copy(a0, res);
            }
            ("SequenceEqual", 2 | 3) => {
                let eq = self.g.equality_function()?;
                let keying = self.keying_arg(cmp_at, a0, key_t)?;
                let eqf = self.tmp(1);
                self.constant(eqf, Const::Nil);
                let plain = self.label();
                self.branch_nil(keying, true, plain);
                self.element(eqf, keying, 1);
                self.bind(plain);
                let (ia, ib, va, vb, r, res) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                let (a_done, differ, end) = (self.label(), self.label(), self.label());
                let b = self.tmp(1);
                self.copy(b, a0 + 1);
                self.open_iter(ia, a0);
                self.open_iter(ib, b);
                let top = self.label();
                self.bind(top);
                self.next_item(va, ia, a_done);
                let b_done = self.label();
                self.next_item(vb, ib, b_done);
                let (user, tested) = (self.label(), self.label());
                self.branch_nil(eqf, false, user);
                self.call_key(eq, &[va, vb], Some(r));
                self.jump(tested);
                self.bind(user);
                self.call_value(eqf, &[va, vb], Some(r));
                self.bind(tested);
                self.branch(r, false, differ);
                self.jump(top);
                self.bind(b_done);
                self.bind(differ);
                self.int32(res, 0);
                self.jump(end);
                self.bind(a_done);
                let drained = self.label();
                self.next_item(vb, ib, drained);
                self.int32(res, 0);
                self.jump(end);
                self.bind(drained);
                self.int32(res, 1);
                self.bind(end);
                self.copy(a0, res);
            }
            ("Aggregate", 2 | 3 | 4) => {
                let (it, v, acc, f, rf) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                self.open_iter(it, a0);
                if n == 2 {
                    self.copy(f, a0 + 1);
                    let (empty, go) = (self.label(), self.label());
                    self.next_item(acc, it, empty);
                    self.jump(go);
                    self.bind(empty);
                    self.throw_new("System.InvalidOperationException", NO_ELEMENTS);
                    self.bind(go);
                } else {
                    self.copy(acc, a0 + 1);
                    self.copy(f, a0 + 2);
                }
                if n == 4 { self.copy(rf, a0 + 3); }
                self.each(it, v, |tx, _| tx.call2(acc, f, acc, v));
                if n == 4 { self.call1(acc, rf, acc); }
                self.copy(a0, acc);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// `IGrouping.Key` of the group in `R(a0)`.
    pub(super) fn group_key(&mut self, a0: usize) {
        let p = self.tmp(2);
        self.copy(p, a0);
        self.constant(p + 1, Const::text(GROUP_KEY));
        self.library(a0, I::RawGet, [p, p + 1]);
    }

    /// Whether `R(reg)` is a lazy query of this module.
    pub(super) fn is_query(&mut self, dst: usize, reg: usize) {
        let p = self.tmp(2);
        self.copy(p, reg);
        self.constant(p + 1, Const::text(MAKER));
        self.library(dst, I::RawGet, [p, p + 1]);
    }

    /// The default member of a comparer, for the receiver that is the absent comparer.
    pub(super) fn default_comparer(&mut self, what: Order, fw: &Fw, a0: usize) -> Result<(), String> {
        match what {
            Order::Equals => {
                let k = self.g.equality_function()?;
                self.call_key(k, &[a0 + 1, a0 + 2], Some(a0));
            }
            Order::Hash => {
                let k = self.g.hash_function()?;
                self.call_key(k, &[a0 + 1], Some(a0));
            }
            Order::Compare => {
                let k = match fw.targs.first() {
                    Some(&t) => self.order_function(t)?,
                    None => self.g.dynamic_order_function()?,
                };
                self.call_key(k, &[a0 + 1, a0 + 2], Some(a0));
            }
        }
        Ok(())
    }

}
