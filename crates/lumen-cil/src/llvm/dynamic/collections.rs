//! Members of the collections the library holds in its own tables, beyond the basic ones of `framework`.
use super::calls::Fw;
use super::tx::Tx;
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::Intrinsic as I;
use lumen_vm::ir::{run, Args, Arith, Compare, Const, Op, Results};


const LIST: &str = "System.Collections.Generic.List`1";
const STACK: &str = "System.Collections.Generic.Stack`1";
const QUEUE: &str = "System.Collections.Generic.Queue`1";
const MAP: &str = "System.Collections.Generic.Dictionary`2";
const SET: &str = "System.Collections.Generic.HashSet`1";
const READONLY: &str = "System.Collections.ObjectModel.ReadOnlyCollection`1";

const INDEX_RANGE: &str = "Index was out of range. Must be non-negative and less than the size of the collection. (Parameter 'index')";
const COUNT_RANGE: &str = "Offset and length were out of bounds for the array or count is greater than the number of elements from index to the end of the source collection.";
const EMPTY_QUEUE: &str = "Queue empty.";
const EMPTY_STACK: &str = "Stack empty.";

/// Intrinsics a virtual member of a collection interface reaches on a library receiver.
pub(super) fn interface_natives(owner: &str, name: &str, params: usize) -> Vec<(Vec<u8>, I)> {
    use abi::*;
    let g = |n: &str| format!("System.Collections.Generic.{n}");
    let o = owner;
    let list = |id| vec![(vec![ON_LIST], id)];
    if o == g("ICollection`1") || o == g("IList`1") || o == g("IReadOnlyCollection`1") || o == g("IReadOnlyList`1") || o == g("ISet`1") {
        return match (name, params) {
            ("Add", 1) if o == g("ISet`1") => vec![(vec![ON_SET], I::SetInsert)],
            ("Add", 1) => vec![(vec![ON_LIST], I::ListPush), (vec![ON_SET], I::SetInsert)],
            ("get_Count", 0) => vec![(vec![ON_LIST, ON_MAP, ON_SET], I::Length)],
            ("Contains", 1) => vec![(vec![ON_LIST], I::ListContains), (vec![ON_SET], I::MapHas)],
            ("Clear", 0) => vec![(vec![ON_LIST], I::ListClear), (vec![ON_MAP, ON_SET], I::MapClear)],
            ("get_Item", 1) => vec![(vec![ON_LIST], I::TableGet)],
            ("set_Item", 2) => vec![(vec![ON_LIST], I::TableSet)],
            ("IndexOf", 1) => list(I::ListSearch),
            ("Insert", 2) => list(I::ListInsert),
            ("RemoveAt", 1) => list(I::ListRemoveAt),
            _ => vec![],
        };
    }
    if (o == "System.IComparable`1" || o == "System.IComparable") && name == "CompareTo" && params == 1 {
        return vec![(vec![ON_TEXT], I::TextCompare)];
    }
    if (o == "System.Collections.ICollection" || o == "System.Collections.IList") && name == "get_Count" {
        return vec![(vec![ON_LIST, ON_MAP, ON_SET], I::Length)];
    }
    if o == "System.Linq.ILookup`2" {
        let on = vec![ON_MAP];
        return match (name, params) {
            ("get_Item", 1) => vec![(on, I::MapGetOrEmpty)],
            ("get_Count", 0) => vec![(on, I::Length)],
            ("Contains", 1) => vec![(on, I::MapHas)],
            _ => vec![],
        };
    }
    if o == "System.Collections.IList" {
        return match (name, params) {
            ("get_Item", 1) => list(I::TableGet),
            ("set_Item", 2) => list(I::TableSet),
            ("Add", 1) => list(I::ListPush),
            ("Contains", 1) => list(I::ListContains),
            ("IndexOf", 1) => list(I::ListSearch),
            ("Insert", 2) => list(I::ListInsert),
            ("RemoveAt", 1) => list(I::ListRemoveAt),
            ("Clear", 0) => list(I::ListClear),
            _ => vec![],
        };
    }
    if o == g("IDictionary`2") || o == g("IReadOnlyDictionary`2") || o == "System.Collections.IDictionary" {
        let on = vec![ON_MAP];
        return match (name, params) {
            ("get_Item", 1) => vec![(on, I::TableGet)],
            ("set_Item", 2) => vec![(on, I::TableSet)],
            ("ContainsKey" | "Contains", 1) => vec![(on, I::MapHas)],
            ("get_Keys", 0) => vec![(on, I::MapKeys)],
            ("get_Values", 0) => vec![(on, I::MapValues)],
            ("Add", 2) => vec![(on, I::MapSet)],
            ("Remove", 1) => vec![(on, I::MapDelete)],
            _ => vec![],
        };
    }
    vec![]
}

impl<'g, 'r> Tx<'g, 'r> {
    fn block(&mut self, regs: &[usize]) -> usize {
        let t = self.tmp(regs.len().max(1));
        for (i, r) in regs.iter().enumerate() { self.copy(t + i, *r); }
        t
    }

    fn found(&mut self, dst: usize, found: usize) {
        let k = self.tmp(1);
        self.int32(k, -1);
        self.compare(dst, Compare::Ne, found, k);
    }

    fn check_index(&mut self, list: usize, index: usize, inclusive: bool) {
        let (len, zero, f, bad, ok) = (self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
        self.library(len, I::Length, [list]);
        self.int32(zero, 0);
        self.compare(f, Compare::Lt, index, zero);
        self.branch(f, true, bad);
        self.compare(f, if inclusive { Compare::Gt } else { Compare::Ge }, index, len);
        self.branch(f, false, ok);
        self.bind(bad);
        self.throw_new("System.ArgumentOutOfRangeException", INDEX_RANGE);
        self.bind(ok);
    }

    fn check_range(&mut self, list: usize, index: usize, count: usize) {
        let (len, zero, end, f, bad, ok) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
        self.library(len, I::Length, [list]);
        self.int32(zero, 0);
        self.compare(f, Compare::Lt, index, zero);
        self.branch(f, true, bad);
        self.compare(f, Compare::Lt, count, zero);
        self.branch(f, true, bad);
        self.binary(end, Arith::Add, index, count);
        self.compare(f, Compare::Gt, end, len);
        self.branch(f, false, ok);
        self.bind(bad);
        self.throw_new("System.ArgumentException", COUNT_RANGE);
        self.bind(ok);
    }

    fn nonempty(&mut self, list: usize, message: &str) {
        let (len, zero, f, ok) = (self.tmp(1), self.tmp(1), self.tmp(1), self.label());
        self.library(len, I::Length, [list]);
        self.int32(zero, 0);
        self.compare(f, Compare::Gt, len, zero);
        self.branch(f, true, ok);
        self.throw_new("System.InvalidOperationException", message);
        self.bind(ok);
    }

    fn sort_function(&mut self, dst: usize, t: crate::types::TypeId) -> Result<(), String> {
        let nil = self.tmp(1);
        self.constant(nil, Const::Nil);
        self.comparer_function(dst, nil, t)
    }

    /// `R(a0)` = the first element a predicate accepts, or the default of the element type.
    fn find_default(&mut self, a0: usize, id: I, rep: super::tx::Rep) -> Result<(), String> {
        let end = self.label();
        self.library(a0, id, [a0, a0 + 1]);
        self.branch_nil(a0, false, end);
        self.default(a0, rep)?;
        self.bind(end);
        Ok(())
    }

    /// The `TryX` shape: the element to the out parameter, a boolean as result.
    fn try_take(&mut self, fw: &Fw, a0: usize, take: I) -> Result<(), String> {
        let t = *fw.targs.first().ok_or("collection member without an element type")?;
        let rep = self.rep_of_type(t)?;
        let (len, zero, f, none, end, v) = (self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label(), self.tmp(1));
        let out = a0 + 1;
        self.library(len, I::Length, [a0]);
        self.int32(zero, 0);
        self.compare(f, Compare::Gt, len, zero);
        self.branch(f, false, none);
        self.library(v, take, [a0]);
        self.store_through(out, v);
        self.int32(a0, 1);
        self.jump(end);
        self.bind(none);
        self.default(v, rep)?;
        self.store_through(out, v);
        self.int32(a0, 0);
        self.bind(end);
        Ok(())
    }

    pub(super) fn collection_members(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let (owner, name) = (fw.owner.as_str(), fw.name.as_str());
        let ps: Vec<&str> = fw.params.iter().map(String::as_str).collect();
        let elem = fw.targs.first().copied();
        if self.reflect_members(fw, a0, n)? { return Ok(true); }
        if self.type_members(fw, a0)? { return Ok(true); }
        let list_like = matches!(owner, LIST | STACK | QUEUE);
        let frozen = match owner {
            "System.Collections.Frozen.FrozenSet`1" => Some(SET),
            "System.Collections.Frozen.FrozenDictionary`2" => Some(MAP),
            _ => None,
        };
        if let Some(as_owner) = frozen {
            let mut held = fw.clone();
            held.owner = as_owner.to_string();
            return self.framework(&held, a0, n);
        }
        match (owner, name, ps.as_slice()) {
            ("System.Threading.Tasks.Parallel", "For", ["i4" | "i8", "i4" | "i8", f]) if f.contains("Action") => {
                let (i, to, f, c, one, top, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
                self.copy(i, a0);
                self.copy(to, a0 + 1);
                self.copy(f, a0 + 2);
                self.int32(one, 1);
                self.bind(top);
                self.compare(c, Compare::Lt, i, to);
                self.branch(c, false, end);
                self.call_value(f, &[i], None);
                self.binary(i, Arith::Add, i, one);
                self.jump(top);
                self.bind(end);
                self.constant(a0, Const::Nil);
                return Ok(true);
            }
            ("System.Threading.Tasks.Parallel", "ForEach", [_, f]) if f.contains("Action") && !f.contains("ParallelLoopState") => {
                let (it, v, f) = (self.tmp(1), self.tmp(1), self.tmp(1));
                self.copy(f, a0 + 1);
                self.open_iter(it, a0);
                self.each(it, v, |tx, _| tx.call_value(f, &[v], None));
                self.constant(a0, Const::Nil);
                return Ok(true);
            }
            ("System.Threading.Tasks.Parallel", "Invoke", [_]) => {
                let (it, v) = (self.tmp(1), self.tmp(1));
                self.open_iter(it, a0);
                self.each(it, v, |tx, _| tx.call_value(v, &[], None));
                self.constant(a0, Const::Nil);
                return Ok(true);
            }
            ("System.Collections.Frozen.FrozenSet", "ToFrozenSet", [_] | [_, _]) => {
                let t = *fw.targs.first().ok_or("ToFrozenSet without an element type")?;
                let (src, cmp) = (self.tmp(1), self.tmp(1));
                self.copy(src, a0);
                if n == 2 { self.copy(cmp, a0 + 1); } else { self.constant(cmp, Const::Nil); }
                self.emit(Op::New { dst: a0, kind: abi::SET, items: vec![] });
                self.keyed_by(a0, cmp, t)?;
                let p = self.tmp(3);
                self.copy(p, a0);
                self.copy(p + 1, src);
                self.int32(p + 2, 0);
                self.library(p, I::SetModify, [p, p + 1, p + 2]);
                return Ok(true);
            }
            ("System.Collections.Frozen.FrozenDictionary", "ToFrozenDictionary", [_] | [_, _]) if ps[0].contains("KeyValuePair") || ps[0].contains("IEnumerable") && fw.targs.len() == 2 => {
                let t = *fw.targs.first().ok_or("ToFrozenDictionary without a key type")?;
                let (src, cmp) = (self.tmp(1), self.tmp(1));
                self.copy(src, a0);
                if n == 2 { self.copy(cmp, a0 + 1); } else { self.constant(cmp, Const::Nil); }
                self.emit(Op::New { dst: a0, kind: abi::MAP, items: vec![] });
                self.keyed_by(a0, cmp, t)?;
                self.fill_map(a0, src);
                return Ok(true);
            }
            _ => {}
        }
        let plain = |tx: &mut Self, id: I| { tx.plain(fw, id, a0, n); Ok(true) };
        match (owner, name, ps.as_slice()) {
            (LIST, "get_Item", [_]) => {
                self.check_index(a0, a0 + 1, false);
                self.emit(Op::GetIndex { dst: a0, on: a0, key: a0 + 1 });
                Ok(true)
            }
            (LIST, "set_Item", [_, _]) => {
                self.check_index(a0, a0 + 1, false);
                self.emit(Op::SetIndex { on: a0, key: a0 + 1, src: a0 + 2 });
                Ok(true)
            }
            (LIST, "RemoveAt", [_]) => {
                self.check_index(a0, a0 + 1, false);
                plain(self, I::ListRemoveAt)
            }
            (LIST, "Insert", [_, _]) => {
                self.check_index(a0, a0 + 1, true);
                plain(self, I::ListInsert)
            }
            (LIST | STACK | QUEUE, "Contains", [_]) => {
                let r = self.tmp(1);
                self.library(r, I::ListSearch, [a0, a0 + 1]);
                self.found(a0, r);
                Ok(true)
            }
            (LIST, "Slice", [_, _]) => {
                self.check_range(a0, a0 + 1, a0 + 2);
                self.binary(a0 + 2, Arith::Add, a0 + 1, a0 + 2);
                self.library(a0, I::ListSlice, [a0, a0 + 1, a0 + 2]);
                Ok(true)
            }
            ("System.Runtime.InteropServices.CollectionsMarshal", "SetCount", [_, _]) => {
                let t = *fw.targs.first().ok_or("SetCount without an element type")?;
                let rep = self.rep_of_type(t)?;
                let (len, c, d, has, grow, top, end, p) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label(), self.label(), self.tmp(3));
                self.library(len, I::Length, [a0]);
                self.compare(c, Compare::Lt, a0 + 1, len);
                self.branch(c, false, grow);
                self.copy(p, a0);
                self.copy(p + 1, a0 + 1);
                self.binary(p + 2, Arith::Sub, len, a0 + 1);
                self.library(has, I::ListReplace, [p, p + 1, p + 2]);
                self.jump(end);
                self.bind(grow);
                self.copy(p, a0);
                self.bind(top);
                self.compare(c, Compare::Lt, len, a0 + 1);
                self.branch(c, false, end);
                self.default(d, rep)?;
                self.copy(p + 1, d);
                self.library(has, I::ListPush, [p, p + 1]);
                self.binary(len, Arith::Add, len, Const::Int32(1));
                self.jump(top);
                self.bind(end);
                Ok(true)
            }
            ("System.Array", "Clear", [_]) => {
                let t = self.tmp(3);
                self.copy(t, a0);
                self.int32(t + 1, 0);
                self.library(t + 2, I::Length, [t]);
                self.library(a0, I::ListClearRange, [t, t + 1, t + 2]);
                Ok(true)
            }
            ("System.Array", "Clear", [_, _, _]) => {
                self.check_range(a0, a0 + 1, a0 + 2);
                self.library(a0, I::ListClearRange, [a0, a0 + 1, a0 + 2]);
                Ok(true)
            }
            ("System.Array", "Sort", [_, y]) if !y.contains("Comparison") && !y.contains("IComparer") => {
                let t = self.tmp(3);
                self.copy(t, a0);
                self.copy(t + 1, a0 + 1);
                self.constant(t + 2, Const::Nil);
                self.library(a0, I::ListSortPaired, [t, t + 1, t + 2]);
                Ok(true)
            }
            ("System.Array", "Sort", [_, _, c]) if c.contains("IComparer") && !c.contains("IComparer`1") => {
                let t = self.tmp(3);
                self.copy(t, a0);
                self.copy(t + 1, a0 + 1);
                self.object_comparer(t + 2, a0 + 2)?;
                self.library(a0, I::ListSortPaired, [t, t + 1, t + 2]);
                Ok(true)
            }
            ("System.Array", "Sort", [_, c]) if c.contains("IComparer") => {
                let t = self.tmp(2);
                self.copy(t, a0);
                if c.contains("IComparer`1") {
                    self.comparer_function(t + 1, a0 + 1, elem.ok_or("Array.Sort without an element type")?)?;
                } else {
                    self.object_comparer(t + 1, a0 + 1)?;
                }
                self.library(a0, I::ListSort, [t, t + 1]);
                Ok(true)
            }
            ("System.Array", "Sort", [_, _, _]) | ("System.Array", "Sort", [_, _, _, _]) if ps[1] == "i4" => {
                self.check_range(a0, a0 + 1, a0 + 2);
                let (t, r, s) = (self.tmp(4), self.tmp(1), self.tmp(2));
                let list = self.tmp(1);
                self.copy(list, a0);
                self.copy(t, a0);
                self.copy(t + 1, a0 + 1);
                self.binary(t + 2, Arith::Add, a0 + 1, a0 + 2);
                self.library(r, I::ListSlice, [t, t + 1, t + 2]);
                self.copy(s, r);
                if n == 4 { self.object_comparer(s + 1, a0 + 3)?; } else { self.constant(s + 1, Const::Nil); }
                self.library(s, I::ListSort, run(s, if n == 4 { 2 } else { 1 }));
                self.copy(t, list);
                self.copy(t + 1, a0 + 1);
                self.copy(t + 2, a0 + 2);
                self.copy(t + 3, r);
                self.library(a0, I::ListReplace, [t, t + 1, t + 2, t + 3]);
                Ok(true)
            }
            ("System.Array", "BinarySearch", [_, _]) | ("System.Array", "BinarySearch", [_, _, _]) => {
                let t = self.tmp(5);
                self.copy(t, a0);
                self.int32(t + 1, 0);
                self.library(t + 2, I::Length, [t]);
                self.copy(t + 3, a0 + 1);
                if n == 3 { self.object_comparer(t + 4, a0 + 2)?; } else { self.constant(t + 4, Const::Nil); }
                self.library(a0, I::ListBinarySearch, [t, t + 1, t + 2, t + 3, t + 4]);
                if let Some(r) = fw.ret { self.normalize(a0, r); }
                Ok(true)
            }
            ("System.Array", "BinarySearch", [_, _, _, _]) | ("System.Array", "BinarySearch", [_, _, _, _, _]) => {
                let t = self.tmp(5);
                for i in 0..4 { self.copy(t + i, a0 + i); }
                if n == 5 {
                    match fw.targs.first() {
                        Some(&e) => self.comparer_function(t + 4, a0 + 4, e)?,
                        None => self.object_comparer(t + 4, a0 + 4)?,
                    }
                } else {
                    self.constant(t + 4, Const::Nil);
                }
                self.library(a0, I::ListBinarySearch, [t, t + 1, t + 2, t + 3, t + 4]);
                if let Some(r) = fw.ret { self.normalize(a0, r); }
                Ok(true)
            }
            (LIST, "IndexOf", [_] | [_, _] | [_, _, _]) => {
                self.library(a0, I::ListSearch, run(a0, n));
                if let Some(r) = fw.ret { self.normalize(a0, r); }
                Ok(true)
            }
            (LIST, "LastIndexOf", [_]) => {
                let t = self.tmp(5);
                let (first, count, flag) = (t + 2, t + 3, t + 4);
                self.copy(t, a0);
                self.copy(t + 1, a0 + 1);
                self.int32(first, 0);
                self.constant(count, Const::Nil);
                self.int32(flag, 1);
                self.library(a0, I::ListSearch, [t, t + 1, t + 2, t + 3, t + 4]);
                if let Some(r) = fw.ret { self.normalize(a0, r); }
                Ok(true)
            }
            (LIST, "Remove", [_]) => {
                let (r, t, no, end) = (self.tmp(1), self.tmp(4), self.label(), self.label());
                self.copy(t, a0);
                self.copy(t + 1, a0 + 1);
                self.library(r, I::ListSearch, [t, t + 1]);
                self.int32(t + 1, -1);
                self.compare(t + 2, Compare::Eq, r, t + 1);
                self.branch(t + 2, true, no);
                self.copy(t + 1, r);
                self.int32(t + 2, 1);
                self.library(r, I::ListReplace, [t, t + 1, t + 2]);
                self.int32(a0, 1);
                self.jump(end);
                self.bind(no);
                self.int32(a0, 0);
                self.bind(end);
                Ok(true)
            }
            (LIST, "RemoveRange", [_, _]) => {
                self.check_range(a0, a0 + 1, a0 + 2);
                self.library(a0, I::ListReplace, [a0, a0 + 1, a0 + 2]);
                Ok(true)
            }
            (LIST, "InsertRange", [_, _]) => {
                self.check_index(a0, a0 + 1, true);
                let t = self.block(&[a0, a0 + 1, a0 + 1, a0 + 2]);
                self.int32(t + 2, 0);
                self.library(a0, I::ListReplace, [t, t + 1, t + 2, t + 3]);
                Ok(true)
            }
            (LIST, "GetRange", [_, _]) => {
                self.check_range(a0, a0 + 1, a0 + 2);
                self.binary(a0 + 2, Arith::Add, a0 + 1, a0 + 2);
                self.library(a0, I::ListSlice, [a0, a0 + 1, a0 + 2]);
                Ok(true)
            }
            (LIST, "get_Capacity", []) => plain(self, I::ListCapacity),
            (LIST, "set_Capacity", [_]) => plain(self, I::ListCapacity),
            (LIST | STACK | QUEUE, "TrimExcess", []) => {
                let t = self.tmp(2);
                self.copy(t, a0);
                self.library(t + 1, I::Length, [t]);
                self.library(a0, I::ListCapacity, [t, t + 1]);
                Ok(true)
            }
            (LIST | STACK | QUEUE, "EnsureCapacity", [_]) => {
                let (cap, f, skip, t) = (self.tmp(1), self.tmp(1), self.label(), self.tmp(2));
                self.copy(t, a0);
                self.copy(t + 1, a0 + 1);
                self.library(cap, I::ListCapacity, [t]);
                self.compare(f, Compare::Gt, a0 + 1, cap);
                self.branch(f, false, skip);
                self.library(cap, I::ListCapacity, [t, t + 1]);
                self.bind(skip);
                self.library(a0, I::ListCapacity, [t]);
                Ok(true)
            }
            (LIST | SET, "RemoveAll" | "RemoveWhere", [_]) => plain(self, I::TableRemoveIf),
            (LIST, "ConvertAll", [_]) => plain(self, I::ListMap),
            (LIST, "Find", [_]) => {
                let rep = self.rep_of_type(elem.ok_or("List without an element type")?)?;
                self.find_default(a0, I::ListFind, rep)?;
                Ok(true)
            }
            (LIST, "FindLast", [_]) => {
                let rep = self.rep_of_type(elem.ok_or("List without an element type")?)?;
                self.find_default(a0, I::ListFindLast, rep)?;
                Ok(true)
            }
            (LIST, "FindLastIndex", [_]) => plain(self, I::ListFindLastIndex),
            (LIST, "BinarySearch", [_]) => {
                let t = self.tmp(5);
                self.copy(t, a0);
                self.int32(t + 1, 0);
                self.library(t + 2, I::Length, [t]);
                self.copy(t + 3, a0 + 1);
                self.constant(t + 4, Const::Nil);
                self.library(a0, I::ListBinarySearch, [t, t + 1, t + 2, t + 3, t + 4]);
                if let Some(r) = fw.ret { self.normalize(a0, r); }
                Ok(true)
            }
            (LIST, "BinarySearch", [_, c]) if c.contains("IComparer") => {
                let t = self.tmp(5);
                self.copy(t, a0);
                self.int32(t + 1, 0);
                self.library(t + 2, I::Length, [t]);
                self.copy(t + 3, a0 + 1);
                self.comparer_function(t + 4, a0 + 2, elem.ok_or("List without an element type")?)?;
                self.library(a0, I::ListBinarySearch, [t, t + 1, t + 2, t + 3, t + 4]);
                if let Some(r) = fw.ret { self.normalize(a0, r); }
                Ok(true)
            }
            (LIST, "BinarySearch", [_, _, _, _]) => {
                let t = self.tmp(5);
                self.copy(t, a0);
                self.copy(t + 1, a0 + 1);
                self.copy(t + 2, a0 + 2);
                self.copy(t + 3, a0 + 3);
                self.comparer_function(t + 4, a0 + 4, elem.ok_or("List without an element type")?)?;
                self.library(a0, I::ListBinarySearch, [t, t + 1, t + 2, t + 3, t + 4]);
                if let Some(r) = fw.ret { self.normalize(a0, r); }
                Ok(true)
            }
            (LIST, "Sort", []) => {
                let t = self.tmp(2);
                self.copy(t, a0);
                match elem.map(|e| self.sort_function(t + 1, e)) {
                    Some(Ok(())) => { self.library(a0, I::ListSort, [t, t + 1]); }
                    _ => self.library(a0, I::ListSort, [t]),
                }
                Ok(true)
            }
            (LIST, "Sort", [c]) if c.contains("IComparer") => {
                let t = self.tmp(2);
                self.copy(t, a0);
                self.comparer_function(t + 1, a0 + 1, elem.ok_or("List without an element type")?)?;
                self.library(a0, I::ListSort, [t, t + 1]);
                Ok(true)
            }
            (LIST, "Sort", [_, _, _]) => {
                let (t, r) = (self.tmp(4), self.tmp(1));
                let list = self.tmp(1);
                self.check_range(a0, a0 + 1, a0 + 2);
                self.copy(list, a0);
                self.copy(t, a0);
                self.copy(t + 1, a0 + 1);
                self.binary(t + 2, Arith::Add, a0 + 1, a0 + 2);
                self.library(r, I::ListSlice, [t, t + 1, t + 2]);
                let s = self.tmp(2);
                self.copy(s, r);
                self.comparer_function(s + 1, a0 + 3, elem.ok_or("List without an element type")?)?;
                self.library(s, I::ListSort, [s, s + 1]);
                self.copy(t, list);
                self.copy(t + 1, a0 + 1);
                self.copy(t + 2, a0 + 2);
                self.copy(t + 3, r);
                self.library(a0, I::ListReplace, [t, t + 1, t + 2, t + 3]);
                Ok(true)
            }
            (LIST, "AsReadOnly", []) => {
                let elem = *fw.targs.first().ok_or("AsReadOnly without an element type")?;
                let def = self.g.rt.ts.known_type(READONLY)?;
                let wrapper = self.g.rt.ts.instantiate_type(def, &[elem])?;
                let ctor = self.g.rt.ts.method_named(wrapper, ".ctor", 1).ok_or("ReadOnlyCollection has no constructor taking a list")?;
                let fwc = self.fw_of(ctor)?;
                self.new_object(Some(ctor), &fwc, a0, 1, 0)?;
                Ok(true)
            }
            (STACK, "ToArray", []) => plain(self, I::ListReversed),
            (QUEUE, "TryDequeue", [_]) => { self.try_take(fw, a0, I::ListShift)?; Ok(true) }
            (QUEUE, "TryPeek", [_]) => { self.try_take(fw, a0, I::ListFirst)?; Ok(true) }
            (STACK, "TryPop", [_]) => { self.try_take(fw, a0, I::ListPop)?; Ok(true) }
            (STACK, "TryPeek", [_]) => { self.try_take(fw, a0, I::ListLast)?; Ok(true) }
            (QUEUE, "Dequeue" | "Peek", []) => {
                self.nonempty(a0, EMPTY_QUEUE);
                plain(self, if name == "Dequeue" { I::ListShift } else { I::ListFirst })
            }
            (STACK, "Pop" | "Peek", []) => {
                self.nonempty(a0, EMPTY_STACK);
                plain(self, if name == "Pop" { I::ListPop } else { I::ListLast })
            }
            (QUEUE, "ToArray", []) => plain(self, I::ListCopy),
            (QUEUE, "EnqueueRange", [_]) => plain(self, I::ListExtend),

            (MAP, "TryAdd", [_, _]) => plain(self, I::MapInsert),
            (MAP, "Add", [_, _]) => {
                let (r, t, ok) = (self.tmp(1), self.tmp(3), self.label());
                self.copy(t, a0);
                self.copy(t + 1, a0 + 1);
                self.copy(t + 2, a0 + 2);
                self.library(r, I::MapInsert, [t, t + 1, t + 2]);
                self.branch(r, true, ok);
                self.throw_new("System.ArgumentException", "An item with the same key has already been added.");
                self.bind(ok);
                Ok(true)
            }
            (MAP, "ContainsValue", [_]) => plain(self, I::MapContainsValue),
            (MAP, "EnsureCapacity", [_]) => { self.copy(a0, a0 + 1); Ok(true) }
            (MAP | SET, "TrimExcess", []) => Ok(true),
            (SET, "EnsureCapacity", [_]) => { self.copy(a0, a0 + 1); Ok(true) }
            (MAP, "GetValueOrDefault", [_, _]) => plain(self, I::MapGet),
            (MAP, "Remove", [_, _]) => {
                let t = *fw.targs.get(1).ok_or("Remove without a value type")?;
                let rep = self.rep_of_type(t)?;
                let (has, v, miss, end, k) = (self.tmp(1), self.tmp(1), self.label(), self.label(), self.tmp(2));
                self.copy(k, a0);
                self.copy(k + 1, a0 + 1);
                self.library(has, I::MapHas, [k, k + 1]);
                self.branch(has, false, miss);
                self.library(v, I::MapGet, [k, k + 1]);
                self.store_through(a0 + 2, v);
                self.library(has, I::MapDelete, [k, k + 1]);
                self.int32(a0, 1);
                self.jump(end);
                self.bind(miss);
                self.default(v, rep)?;
                self.store_through(a0 + 2, v);
                self.int32(a0, 0);
                self.bind(end);
                Ok(true)
            }
            (MAP | SET, "get_Comparer", []) => { self.constant(a0, Const::Nil); Ok(true) }
            (SET, "Add", [_]) => plain(self, I::SetInsert),
            (SET, "Clear", []) => plain(self, I::MapClear),
            (SET, "UnionWith" | "IntersectWith" | "ExceptWith" | "SymmetricExceptWith", [_]) => {
                self.int32(a0 + 2, match name { "UnionWith" => 0, "IntersectWith" => 1, "ExceptWith" => 2, _ => 3 });
                self.library(a0, I::SetModify, [a0, a0 + 1, a0 + 2]);
                Ok(true)
            }
            (SET, "IsSubsetOf" | "IsProperSubsetOf" | "IsSupersetOf" | "IsProperSupersetOf" | "Overlaps" | "SetEquals", [_]) => {
                self.int32(a0 + 2, match name { "IsSubsetOf" => 0, "IsProperSubsetOf" => 1, "IsSupersetOf" => 2, "IsProperSupersetOf" => 3, "Overlaps" => 4, _ => 5 });
                self.library(a0, I::SetRelation, [a0, a0 + 1, a0 + 2]);
                Ok(true)
            }
            ("System.Runtime.CompilerServices.RuntimeHelpers", "IsReferenceOrContainsReferences", []) => {
                let t = *fw.targs.first().ok_or("IsReferenceOrContainsReferences without a type")?;
                let rep = self.rep_of_type(t)?;
                let plain = !matches!(rep, super::tx::Rep::Ref | super::tx::Rep::Struct(_) | super::tx::Rep::Lib | super::tx::Rep::Addr);
                self.int32(a0, i32::from(!plain));
                Ok(true)
            }
            ("System.Collections.Comparer", "Compare", [_, _]) if fw.has_this => {
                let order = self.g.dynamic_order_function()?;
                self.call_key(order, &[a0 + 1, a0 + 2], Some(a0));
                Ok(true)
            }
            ("System.RuntimeTypeHandle", "CreateInstanceForAnotherGenericParameter", _) => {
                self.constant(a0, Const::Nil);
                Ok(true)
            }
            ("System.Collections.Generic.ComparerHelpers", "CreateDefaultComparer" | "CreateDefaultEqualityComparer" | "CreateInstanceForAnotherGenericParameter" | "TryCreateNullableComparer" | "TryCreateNullableEqualityComparer", _) => {
                self.constant(a0, Const::Nil);
                Ok(true)
            }
            ("System.SZArrayHelper" | "System.Array", "GetEnumerator", []) | ("System.SZArrayHelper", "GetEnumerator", [_]) => {
                self.enum_new(a0, a0);
                Ok(true)
            }
            _ if list_like || matches!(owner, MAP | SET) => self.unmapped_member(fw),
            _ => Ok(false),
        }
    }

    /// Members the library has no table operation for must not run the framework body on a table.
    fn unmapped_member(&mut self, fw: &Fw) -> Result<bool, String> {
        let known = [
            "Add", "get_Count", "get_Item", "set_Item", "Clear", "Contains", "IndexOf", "RemoveAt", "Insert", "ForEach", "Exists", "TrueForAll",
            "FindIndex", "FindAll", "Sort", "Reverse", "ToArray", "AddRange", "Push", "Pop", "Peek", "Enqueue", "Dequeue", "ContainsKey",
            "get_Keys", "get_Values", "TryGetValue", "GetValueOrDefault", "Remove", "GetEnumerator", ".ctor", "CopyTo", "Dispose", "MoveNext",
            "get_Current", "ToString", "GetHashCode", "Equals", "GetType",
        ];
        if known.contains(&fw.name.as_str()) { return Ok(false); }
        Err(format!("{}::{} has no mapping", fw.owner, fw.name))
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    /// `R(dst)` = the comparison function of a non-generic `IComparer` value; absent means the default order.
    fn object_comparer(&mut self, dst: usize, comparer: usize) -> Result<(), String> {
        let iface = self.g.rt.ts.known_type("System.Collections.IComparer")?;
        let decl = self.g.rt.ts.method_named(iface, "Compare", 2).ok_or("IComparer.Compare is missing")?;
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
        let (end, keep, p) = (self.label(), self.label(), self.tmp(2));
        self.branch_nil(comparer, false, keep);
        self.constant(dst, Const::Nil);
        self.jump(end);
        self.bind(keep);
        self.closure(p, user);
        self.copy(p + 1, comparer);
        self.library(dst, I::Bind, [p, p + 1]);
        self.bind(end);
        Ok(())
    }
}
