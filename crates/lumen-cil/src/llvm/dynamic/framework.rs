//! Framework members bound by exact identity to library intrinsics.
use super::calls::Fw;
use super::tx::{text, Rep, Tx};
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::{Intrinsic as I, Service};
use lumen_vm::bytecode::jit::llvm::dynamic::Const;

const EQ: u32 = 0;
const NE: u32 = 1;

/// Intrinsics a virtual framework member reaches on a library receiver.
pub(super) fn native_for(owner: &str, name: &str, params: usize) -> Option<(Vec<u8>, I)> {
    native_all(owner, name, params).into_iter().next()
}

/// Every intrinsic a virtual framework member reaches, with the receiver kinds each one serves.
pub(super) fn native_all(owner: &str, name: &str, params: usize) -> Vec<(Vec<u8>, I)> {
    use abi::*;
    let all = vec![ON_TEXT, ON_LIST, ON_MAP, ON_SET, ON_NUMBER, ON_BOOL, ON_FUNCTION];
    match (owner, name, params) {
        ("System.Object", "ToString", 0) => vec![(all, I::ToText)],
        ("System.Object", "GetHashCode", 0) => vec![(all, I::KeyHash)],
        ("System.Object", "Equals", 1) => vec![(all, I::KeyEqual)],
        _ => super::collections::interface_natives(owner, name, params),
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    pub(super) fn char_text(&mut self, reg: usize) {
        self.intr(reg, I::TextFromUnits, reg, 1);
    }

    pub(super) fn prim_owner(owner: &str) -> bool {
        matches!(owner, "System.Int32" | "System.Int64" | "System.Double" | "System.Single" | "System.Boolean" | "System.Char"
            | "System.Byte" | "System.SByte" | "System.Int16" | "System.UInt16" | "System.UInt32" | "System.UInt64")
    }

    /// The result of an intrinsic over the arguments, normalised to the .NET type.
    pub(super) fn plain(&mut self, fw: &Fw, id: I, a0: usize, n: usize) {
        self.intr(a0, id, a0, n);
        if let Some(r) = fw.ret { self.normalize(a0, r); }
    }

    fn print(&mut self, fw: &Fw, a0: usize, n: usize, id: I) -> Result<bool, String> {
        match n {
            0 => {}
            1 => match fw.params[0].as_str() {
                "bool" => self.convert(a0, a0, abi::BOOL, 0),
                "char" => self.char_text(a0),
                "u4" => {
                    self.convert(a0, a0, abi::INT, 0);
                    self.arith_k(a0, a0, Const::Int(0xffff_ffff), abi::ARITH_AND);
                }
                "u8" => self.u64_text(a0, a0),
                "object[]" | "char[]" | "string[]" => return Ok(false),
                _ => {}
            },
            _ => {
                if fw.params[0] != "string" || fw.params[1..].iter().any(|p| p.ends_with("[]") || p == "System.ReadOnlySpan`1<object>") {
                    return Ok(false);
                }
                if !self.format_template(a0, n, false)? {
                    self.intr(a0, I::TextFormatBraces, a0, n);
                }
            }
        }
        self.intr(a0, id, a0, if n == 0 { 0 } else { 1 });
        Ok(true)
    }

    pub fn framework(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        if !self.mapped_member(fw, a0, n)? { return Ok(false); }
        // Collections hold their own structs, so what leaves one is a copy.
        if fw.ret.is_some_and(|r| r.is_struct()) { self.svc(Service::CopyValue, a0, a0, 0, 0); }
        if matches!(fw.name.as_str(), "ToArray" | "ToList" | "GetRange" | "Clone") {
            if let Some(&t) = fw.targs.first() {
                if self.rep_of_type(t).is_ok_and(|r| r.is_struct()) { self.own_elements(a0)?; }
            }
        }
        Ok(true)
    }

    /// Replaces the structs in the list `R(list)` with copies.
    fn own_elements(&mut self, list: usize) -> Result<(), String> {
        let key = self.g.synth("$own.elements", 1, |tx| {
            let (i, n, c, v, top, end) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.label(), tx.label());
            tx.svc(Service::Len, n, 0, 0, 0);
            tx.int32(i, 0);
            tx.bind(top);
            tx.compare(c, i, n, 2);
            tx.branch(c, false, end);
            tx.svc(Service::GetIndex, v, 0, i, 0);
            tx.svc(Service::CopyValue, v, v, 0, 0);
            tx.svc(Service::SetIndex, v, 0, i, 0);
            tx.arith_k(i, i, lumen_vm::bytecode::jit::llvm::dynamic::Const::Int32(1), 0);
            tx.jump(top);
            tx.bind(end);
            tx.give(0);
            Ok(())
        })?;
        let f = self.tmp(1);
        self.closure(f, key);
        self.call_value(f, &[list], Some(list));
        Ok(())
    }

    fn mapped_member(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        if !(fw.has_this && Self::prim_owner(&fw.owner) && fw.name != ".ctor") { return self.mapped_member_of(fw, a0, n); }
        let address = self.tmp(1);
        self.copy(address, a0);
        let mapped = self.mapped_member_of(fw, a0, n)?;
        if !mapped { self.copy(a0, address); }
        Ok(mapped)
    }

    fn mapped_member_of(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let (owner, name) = (fw.owner.as_str(), fw.name.as_str());
        if fw.has_this && Self::prim_owner(owner) && name != ".ctor" {
            self.deref(a0, a0);
            if owner == "System.Boolean" && name == "ToString" {
                return self.bool_text(a0);
            }
        }
        if self.collection_members(fw, a0, n)? { return Ok(true); }
        let ps: Vec<&str> = fw.params.iter().map(String::as_str).collect();
        let r = fw.ret;
        let p = |tx: &mut Self, id: I| { tx.plain(fw, id, a0, n); Ok(true) };
        match (owner, name, ps.as_slice()) {
            ("System.Object" | "System.ValueType" | "System.Enum", ".ctor", []) => Ok(true),
            ("System.Runtime.ExceptionServices.ExceptionDispatchInfo", "Capture", _) => {
                let (e, t) = (self.tmp(1), self.tmp(1));
                self.copy(e, a0);
                self.exception_trace(t, e);
                self.svc(Service::New, a0, a0, 0, abi::OBJECT);
                self.set_field(a0, "e", e);
                self.set_field(a0, "t", t);
                Ok(true)
            }
            ("System.Runtime.ExceptionServices.ExceptionDispatchInfo", "get_SourceException", _) => {
                self.get_field(a0, a0, "e");
                Ok(true)
            }
            ("System.Runtime.ExceptionServices.ExceptionDispatchInfo", "Throw", _) => {
                let (e, w) = (self.tmp(1), self.tmp(3));
                self.get_field(e, a0, "e");
                self.get_field(w, a0, "t");
                self.load(w + 1, text("\n--- End of stack trace from previous location ---"));
                self.svc(Service::Concat, w, w, w + 1, 0);
                self.set_field(e, "$trace", w);
                self.svc(Service::Throw, e, 0, 0, abi::THROW_KEEPS_FRAMES);
                Ok(true)
            }
            ("System.Collections.Generic.EqualityComparer`1" | "System.Collections.Generic.Comparer`1", "get_Default", []) => {
                self.load(a0, Const::Nil);
                Ok(true)
            }
            ("System.SR", _, _) => self.resource_text(fw, a0, n),
            ("System.Runtime.CompilerServices.RuntimeHelpers", "InitializeArray", [_, _]) => {
                self.initialize_array(a0)?;
                Ok(true)
            }
            ("System.Console", "WriteLine", _) => self.print(fw, a0, n, I::Print),
            ("System.Console", "Write", _) if n == 1 => self.print(fw, a0, n, I::Write),

            ("System.String", "get_Length", []) => p(self, I::Length),
            ("System.String", "get_Chars", [_]) => {
                self.plain(fw, I::TextUnitAt, a0, n);
                let ok = self.label();
                self.branch_nil(a0, false, ok);
                self.fail(lumen_vm::aot_abi::BOUNDS);
                self.bind(ok);
                Ok(true)
            }
            ("System.String", "Concat", ps) if (2..=4).contains(&ps.len()) && !ps.iter().any(|x| x.ends_with("[]") || x.contains('`')) => {
                for (i, x) in ps.iter().enumerate() { if *x == "char" { self.char_text(a0 + i); } }
                self.svc(Service::Concat, a0, a0, a0 + n - 1, 0);
                Ok(true)
            }
            ("System.String", "Substring", [_] | [_, _]) => { self.check_substring(a0, n); p(self, I::TextSubstring) }
            ("System.String", "Contains", ["string"]) => p(self, I::TextContains),
            ("System.String", "StartsWith", ["string"]) => p(self, I::TextStartsWith),
            ("System.String", "EndsWith", ["string"]) => p(self, I::TextEndsWith),
            ("System.String", "IndexOf", ["string"]) => p(self, I::TextFind),
            ("System.String", "IndexOf", ["char"]) => { self.char_text(a0 + 1); p(self, I::TextFind) }
            ("System.String", "ToUpper" | "ToUpperInvariant", []) => p(self, I::TextUpper),
            ("System.String", "ToLower" | "ToLowerInvariant", []) => p(self, I::TextLower),
            ("System.String", "Trim", []) => p(self, I::TextTrim),
            ("System.String", "TrimStart", []) => p(self, I::TextTrimStart),
            ("System.String", "TrimEnd", []) => p(self, I::TextTrimEnd),
            ("System.String", "Replace", ["string", "string"]) => p(self, I::TextReplace),
            ("System.String", "Replace", ["char", "char"]) => { self.char_text(a0 + 1); self.char_text(a0 + 2); p(self, I::TextReplace) }
            ("System.String", "PadLeft", [_]) => p(self, I::TextPadStart),
            ("System.String", "PadRight", [_]) => p(self, I::TextPadEnd),
            ("System.String", "Split", ["char"]) => { self.char_text(a0 + 1); p(self, I::TextSplit) }
            ("System.String", "Join", ["string", "string[]"]) => {
                let t = self.tmp(2);
                self.copy(t, a0);
                self.copy(t + 1, a0 + 1);
                self.intr(a0, I::TextJoin, t, 2);
                Ok(true)
            }
            ("System.String", "ToString", []) => Ok(true),
            ("System.String", "op_Equality" | "Equals", ["string", "string"]) => { self.eq_int(a0, a0, a0 + 1, EQ); Ok(true) }
            ("System.String", "Equals", ["string"]) => { self.eq_int(a0, a0, a0 + 1, EQ); Ok(true) }
            ("System.String", "op_Inequality", ["string", "string"]) => { self.eq_int(a0, a0, a0 + 1, NE); Ok(true) }
            ("System.String", "IsNullOrEmpty", ["string"]) => {
                let (yes, end) = (self.label(), self.label());
                self.branch_nil(a0, true, yes);
                self.svc(Service::Len, a0, a0, 0, 0);
                self.int32(a0 + 1, 0);
                self.eq_int(a0, a0, a0 + 1, EQ);
                self.jump(end);
                self.bind(yes);
                self.int32(a0, 1);
                self.bind(end);
                Ok(true)
            }

            ("System.Math", "Abs", [t]) if matches!(*t, "i4" | "i8") => {
                let (k, c, ok) = (self.tmp(1), self.tmp(1), self.label());
                if *t == "i4" { self.load(k, Const::Int32(i32::MIN)); } else { self.load(k, Const::Int(i64::MIN)); }
                self.compare(c, a0, k, EQ);
                self.branch(c, false, ok);
                self.fail(abi::OVERFLOW);
                self.bind(ok);
                p(self, I::Abs)
            }

            ("System.Math" | "System.MathF", m, _) => {
                let id = match m {
                    "Sqrt" => I::Sqrt, "Abs" => I::Abs, "Floor" => I::Floor, "Ceiling" => I::Ceil, "Pow" => I::Pow,
                    "Sin" => I::Sin, "Cos" => I::Cos, "Tan" => I::Tan, "Atan" => I::Atan, "Atan2" => I::Atan2,
                    "Asin" => I::Asin, "Acos" => I::Acos, "Exp" => I::Exp, "Log" if n == 1 => I::Log, "Log10" => I::Log10,
                    "Max" => I::Max, "Min" => I::Min, "Truncate" => I::Truncate, "Sign" => I::Sign, "Round" if n == 1 => I::RoundEven,
                    _ => return self.library_members(fw, a0, n),
                };
                p(self, id)
            }

            ("System.Collections.Generic.List`1", "Add", [_]) => p(self, I::ListPush),
            ("System.Collections.Generic.List`1" | "System.Collections.Generic.Stack`1" | "System.Collections.Generic.Queue`1", "get_Count", []) => p(self, I::Length),
            ("System.Collections.Generic.List`1", "get_Item", [_]) => { self.svc(Service::GetIndex, a0, a0, a0 + 1, 0); Ok(true) }
            ("System.Collections.Generic.List`1", "set_Item", [_, _]) => { self.svc(Service::SetIndex, a0 + 2, a0, a0 + 1, 0); Ok(true) }
            ("System.Collections.Generic.List`1" | "System.Collections.Generic.Stack`1" | "System.Collections.Generic.Queue`1", "Clear", []) => p(self, I::ListClear),
            ("System.Collections.Generic.List`1", "Contains", [_]) => p(self, I::ListContains),
            ("System.Collections.Generic.List`1", "IndexOf", [_]) => p(self, I::ListIndexOf),
            ("System.Collections.Generic.List`1", "RemoveAt", [_]) => p(self, I::ListRemoveAt),
            ("System.Collections.Generic.List`1", "Insert", [_, _]) => p(self, I::ListInsert),
            ("System.Collections.Generic.List`1", "Remove", [_]) => {
                let (c, t, no, end) = (self.tmp(1), self.tmp(2), self.label(), self.label());
                self.copy(t, a0);
                self.copy(t + 1, a0 + 1);
                self.intr(c, I::ListContains, t, 2);
                self.branch(c, false, no);
                self.intr(c, I::ListRemoveValue, t, 2);
                self.int32(a0, 1);
                self.jump(end);
                self.bind(no);
                self.int32(a0, 0);
                self.bind(end);
                Ok(true)
            }
            ("System.Collections.Generic.List`1", "ForEach", [_]) => p(self, I::ListForEach),
            ("System.Collections.Generic.List`1", "Exists", [_]) => p(self, I::ListSome),
            ("System.Collections.Generic.List`1", "TrueForAll", [_]) => p(self, I::ListEvery),
            ("System.Collections.Generic.List`1", "FindIndex", [_]) => p(self, I::ListFindIndex),
            ("System.Collections.Generic.List`1", "FindAll", [_]) => p(self, I::ListFilter),
            ("System.Collections.Generic.List`1", "Sort", [c]) if c.contains("Comparison") => p(self, I::ListSort),
            ("System.Collections.Generic.Queue`1" | "System.Collections.Generic.Stack`1", "Contains", [_]) => p(self, I::ListContains),
            ("System.Collections.Generic.Dictionary`2", "GetValueOrDefault", [_]) => {
                let vt = *fw.targs.get(1).ok_or("GetValueOrDefault without a value type")?;
                let rep = self.rep_of_type(vt)?;
                self.default(a0 + 2, rep)?;
                self.intr(a0, I::MapGet, a0, 3);
                Ok(true)
            }
            ("System.Collections.Generic.Dictionary`2", "TryAdd", [_, _]) => {
                let (c, t, no, end) = (self.tmp(1), self.tmp(2), self.label(), self.label());
                self.copy(t, a0);
                self.copy(t + 1, a0 + 1);
                self.intr(c, I::MapHas, t, 2);
                self.branch(c, true, no);
                self.intr(c, I::MapSet, a0, 3);
                self.int32(a0, 1);
                self.jump(end);
                self.bind(no);
                self.int32(a0, 0);
                self.bind(end);
                Ok(true)
            }
            ("System.Collections.Generic.List`1", "Sort", []) => p(self, I::ListSort),
            ("System.Collections.Generic.List`1", "Reverse", []) => p(self, I::ListReverse),
            ("System.Collections.Generic.List`1", "ToArray", []) => p(self, I::ListCopy),
            ("System.Collections.Generic.List`1", "AddRange", [_]) => p(self, I::ListExtend),
            ("System.Collections.Generic.Stack`1", "Push", [_]) => p(self, I::ListPush),
            ("System.Collections.Generic.Stack`1", "Pop", []) => p(self, I::ListPop),
            ("System.Collections.Generic.Stack`1", "Peek", []) => p(self, I::ListLast),
            ("System.Collections.Generic.Queue`1", "Enqueue", [_]) => p(self, I::ListPush),
            ("System.Collections.Generic.Queue`1", "Dequeue", []) => p(self, I::ListShift),
            ("System.Collections.Generic.Queue`1", "Peek", []) => p(self, I::ListFirst),

            ("System.Collections.Generic.Dictionary`2", "get_Item", [_]) => { self.svc(Service::GetIndex, a0, a0, a0 + 1, 0); Ok(true) }
            ("System.Collections.Generic.Dictionary`2", "set_Item", [_, _]) => { self.svc(Service::SetIndex, a0 + 2, a0, a0 + 1, 0); Ok(true) }
            ("System.Collections.Generic.Dictionary`2", "Add", [_, _]) => p(self, I::MapSet),
            ("System.Collections.Generic.Dictionary`2", "ContainsKey", [_]) => p(self, I::MapHas),
            ("System.Collections.Generic.Dictionary`2", "get_Count", []) => p(self, I::MapSize),
            ("System.Collections.Generic.Dictionary`2", "Remove", [_]) => p(self, I::MapDelete),
            ("System.Collections.Generic.Dictionary`2", "Clear", []) => p(self, I::MapClear),
            ("System.Collections.Generic.Dictionary`2", "get_Keys", []) => p(self, I::MapKeys),
            ("System.Collections.Generic.Dictionary`2", "get_Values", []) => p(self, I::MapValues),
            ("System.Collections.Generic.Dictionary`2", "TryGetValue", [_, _]) => {
                let vt = *fw.targs.get(1).ok_or("TryGetValue without a value type")?;
                let rep = self.rep_of_type(vt)?;
                let (has, end, miss, t) = (self.label(), self.label(), self.label(), self.tmp(2));
                self.copy(t, a0);
                self.copy(t + 1, a0 + 1);
                let out = a0 + 2;
                let found = self.tmp(1);
                self.intr(found, I::MapHas, t, 2);
                self.branch(found, false, miss);
                let v = self.tmp(1);
                self.intr(v, I::MapGet, t, 2);
                self.store_through(out, v);
                self.int32(a0, 1);
                self.jump(end);
                self.bind(miss);
                let _ = has;
                self.default(v, rep)?;
                self.store_through(out, v);
                self.int32(a0, 0);
                self.bind(end);
                Ok(true)
            }
            ("System.Collections.Generic.HashSet`1", "Contains", [_]) => p(self, I::MapHas),
            ("System.Collections.Generic.HashSet`1", "get_Count", []) => p(self, I::MapSize),
            ("System.Collections.Generic.HashSet`1", "Remove", [_]) => p(self, I::MapDelete),
            ("System.Collections.Generic.HashSet`1", "Add", [_]) => {
                let (has, t) = (self.tmp(1), self.tmp(2));
                self.copy(t, a0);
                self.copy(t + 1, a0 + 1);
                self.intr(has, I::MapHas, t, 2);
                self.intr(t, I::SetAdd, t, 2);
                self.convert(has, has, abi::INT32, 0);
                self.arith_k(a0, has, Const::Int32(1), abi::ARITH_XOR);
                Ok(true)
            }

            (_, ".ctor", _) if self.exception_owner(fw) => {
                self.exception_ctor(fw, a0);
                Ok(true)
            }
            (_, "get_ParamName", []) if self.exception_owner(fw) => { self.exception_field(a0, "param"); Ok(true) }
            (_, "get_TypeName", []) if self.exception_owner(fw) => { self.exception_field(a0, "typeName"); Ok(true) }
            (_, "get_ActualValue", []) if self.exception_owner(fw) => { self.exception_field(a0, "actual"); Ok(true) }
            (_, "get_Message", []) if self.exception_owner(fw) => { self.exception_message(a0, a0); Ok(true) }
            (_, "GetBaseException", []) if self.exception_owner(fw) => {
                let (cur, p, inner, top, done) = (self.tmp(1), self.tmp(2), self.tmp(1), self.label(), self.label());
                self.copy(cur, a0);
                self.bind(top);
                self.copy(p, cur);
                self.load(p + 1, text("inner"));
                self.intr(inner, I::RawGet, p, 2);
                self.branch_nil(inner, true, done);
                self.copy(cur, inner);
                self.jump(top);
                self.bind(done);
                self.copy(a0, cur);
                Ok(true)
            }
            (_, "get_StackTrace", []) if self.exception_owner(fw) => {
                self.g.trace = true;
                let e = self.tmp(1);
                self.copy(e, a0);
                self.exception_trace(a0, e);
                Ok(true)
            }
            (_, "get_Source" | "get_HelpLink" | "get_TargetSite", []) if self.exception_owner(fw) => {
                self.load(a0, Const::Nil);
                Ok(true)
            }
            (_, "get_HResult", []) if self.exception_owner(fw) => {
                self.load(a0, Const::Int32(-2_146_233_088));
                Ok(true)
            }
            (_, "get_Data", []) if self.exception_owner(fw) => {
                let (d, ok) = (self.tmp(1), self.label());
                let p = self.tmp(2);
                self.copy(p, a0);
                self.load(p + 1, text("data"));
                self.intr(d, I::RawGet, p, 2);
                self.branch_nil(d, false, ok);
                self.svc(Service::New, d, d, 0, abi::MAP);
                self.set_field(a0, "data", d);
                self.bind(ok);
                self.copy(a0, d);
                Ok(true)
            }
            (_, "get_InnerException", []) if self.exception_owner(fw) => {
                let p = self.tmp(2);
                self.copy(p, a0);
                self.load(p + 1, text("inner"));
                self.intr(a0, I::RawGet, p, 2);
                Ok(true)
            }

            ("System.UInt32", "ToString", []) => {
                self.convert(a0, a0, abi::INT, 0);
                self.arith_k(a0, a0, Const::Int(0xffff_ffff), abi::ARITH_AND);
                self.intr(a0, I::ToText, a0, 1);
                Ok(true)
            }
            ("System.UInt64", "ToString", []) => {
                self.u64_text(a0, a0);
                Ok(true)
            }
            ("System.Int32" | "System.Int64" | "System.Double" | "System.Single", "ToString", []) => {
                self.intr(a0, I::ToText, a0, 1);
                Ok(true)
            }
            ("System.Int32" | "System.Int64", "Parse", ["string"]) => p(self, I::ParseInteger),
            ("System.Double", "Parse", ["string"]) => p(self, I::ParseNumber),
            _ => self.library_members(fw, a0, n),
        }
    }

    /// Members bound in the sequence, task and text modules.
    fn library_members(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        if self.seq_framework(fw, a0, n)? { return Ok(true); }
        if self.linq_framework(fw, a0, n)? { return Ok(true); }
        if self.memory_framework(fw, a0, n)? { return Ok(true); }
        if self.pointer_framework(fw, a0, n)? { return Ok(true); }
        if self.task_framework(fw, a0, n)? { return Ok(true); }
        if self.delegate_framework(fw, a0, n)? { return Ok(true); }
        if self.span_framework(fw, a0, n)? { return Ok(true); }
        if self.arrays_framework(fw, a0, n)? { return Ok(true); }
        if self.strings_framework(fw, a0, n)? { return Ok(true); }
        if self.numbers_framework(fw, a0, n)? { return Ok(true); }
        if self.platform_framework(fw, a0, n)? { return Ok(true); }
        if self.enum_framework(fw, a0, n)? { return Ok(true); }
        if self.enum_by_type(fw, a0, n)? { return Ok(true); }
        if self.sync_framework(fw, a0, n)? { return Ok(true); }
        if self.random_framework(fw, a0, n)? { return Ok(true); }
        if self.activator_framework(fw, a0, n)? { return Ok(true); }
        self.text_framework(fw, a0, n)
    }

    fn eq_int(&mut self, dst: usize, a: usize, b: usize, op: u32) {
        self.compare(dst, a, b, op);
        self.convert(dst, dst, abi::INT32, 0);
    }

    pub(super) fn bool_text(&mut self, a0: usize) -> Result<bool, String> {
        let (f, end) = (self.label(), self.label());
        self.branch(a0, false, f);
        self.load(a0, text("True"));
        self.jump(end);
        self.bind(f);
        self.load(a0, text("False"));
        self.bind(end);
        Ok(true)
    }

    /// `SR` members: the framework's own message texts, read from its resources at compile time.
    fn resource_text(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let corelib = self.g.rt.ts.universe.assembly_named(crate::corelib::framework::CORELIB).ok_or("the core library is missing")?;
        let owner_asm = fw.owner_type.and_then(|t| self.g.rt.ts.ty(t).def).map(|d| d.asm).filter(|a| *a != corelib);
        let assembly = self.g.rt.ts.universe.get(owner_asm.unwrap_or(corelib)).clone();
        let strings = if owner_asm.is_some() { crate::corelib::resources::assembly_strings(&assembly) } else { crate::corelib::resources::corelib_strings(&assembly) };
        let name = fw.name.as_str();
        match name {
            "GetResourceString" => {
                let key = self.lit(a0).ok_or("SR.GetResourceString with a key that is not a literal")?;
                let message = strings.get(&*key).cloned().unwrap_or_else(|| key.to_string());
                self.load(a0, text(&message));
            }
            "Format" => {
                let mut formatted = fw.clone();
                formatted.owner = "System.String".into();
                return self.text_framework(&formatted, a0, n);
            }
            "UsingResourceKeys" | "get_UsingResourceKeys" => self.int32(a0, 0),
            _ if name.starts_with("get_") && fw.params.is_empty() => {
                let message = strings.get(&name[4..]).ok_or_else(|| format!("the framework text {}", &name[4..]))?;
                self.load(a0, text(message));
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// The fields an exception constructor sets: message, parameter name, offending value and inner exception.
    fn exception_ctor(&mut self, fw: &Fw, a0: usize) {
        let param_first = matches!(fw.owner.as_str(), "System.ArgumentNullException" | "System.ArgumentOutOfRangeException");
        let argument = param_first || fw.owner == "System.ArgumentException";
        let mut strings = Vec::new();
        for (i, p) in fw.params.iter().enumerate() {
            let at = a0 + 1 + i;
            match p.as_str() {
                "string" => strings.push(at),
                "object" => self.set_field(a0, "actual", at),
                other if other.starts_with("System.") => self.set_field(a0, "inner", at),
                _ => {}
            }
        }
        let (message, param) = match (argument, param_first, strings.as_slice()) {
            (true, true, [p]) => (None, Some(*p)),
            (true, true, [p, m, ..]) => (Some(*m), Some(*p)),
            (true, false, [m, p, ..]) => (Some(*m), Some(*p)),
            (_, _, [m, ..]) => (Some(*m), None),
            _ => (None, None),
        };
        if let Some(m) = message { self.set_field(a0, "message", m); }
        if let Some(p) = param { self.set_field(a0, "param", p); }
    }

    fn exception_field(&mut self, a0: usize, name: &str) {
        let p = self.tmp(2);
        self.copy(p, a0);
        self.load(p + 1, text(name));
        self.intr(a0, I::RawGet, p, 2);
    }

    fn exception_owner(&mut self, fw: &Fw) -> bool {
        let Some(t) = fw.owner_type else { return false };
        let mut cur = Some(t);
        while let Some(c) = cur {
            if &*self.g.rt.ts.ty(c).name == "System.Exception" { return true; }
            cur = self.g.rt.ts.base_of(c);
        }
        false
    }

}

#[allow(unused)]
fn unused(_: Rep) {}
