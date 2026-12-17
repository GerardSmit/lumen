//! Bulk element moves on the library's lists: `Buffer.Memmove<T>`, `Array.Copy`, `Array.Resize`,
//! `List<T>.CopyTo`. The bodies below them move raw bytes, so the public operation is mapped.
use super::calls::Fw;
use super::tx::{Rep, Tx};
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::ir::{Arith, Compare, Const, Narrow, Op};

const SOURCE_TOO_SHORT: &str = "Source array was not long enough. Check the source index, length, and the array's lower bounds. (Parameter 'sourceArray')";

impl<'g, 'r> Tx<'g, 'r> {
    /// Copies `R(cnt)` elements `R(st)[ss..]` to `R(dt)[ds..]`, correct for overlapping ranges.
    /// Value tables are copied, anything else is shared.
    pub(super) fn move_run(&mut self, dt: usize, ds: usize, st: usize, ss: usize, cnt: usize) {
        let staged = self.tmp(1);
        self.emit(Op::NewFilled { dst: staged, count: cnt, fill: Const::Nil });
        for read in [true, false] {
            let (i, c, k, v, top, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
            self.int32(i, 0);
            self.bind(top);
            self.compare(c, Compare::Lt, i, cnt);
            self.branch(c, false, end);
            if read {
                self.binary(k, Arith::Add, ss, i);
                self.emit(Op::GetIndex { dst: v, on: st, key: k });
                self.emit(Op::CopyValue { dst: v, src: v });
                self.emit(Op::SetIndex { on: staged, key: i, src: v });
            } else {
                self.emit(Op::GetIndex { dst: v, on: staged, key: i });
                self.binary(k, Arith::Add, ds, i);
                self.emit(Op::SetIndex { on: dt, key: k, src: v });
            }
            self.binary(i, Arith::Add, i, Const::Int32(1));
            self.jump(top);
            self.bind(end);
        }
    }

    fn address_parts(&mut self, table: usize, key: usize, addr: usize) {
        let k = self.tmp(1);
        self.int32(k, 0);
        self.emit(Op::GetIndex { dst: table, on: addr, key: k });
        self.int32(k, 1);
        self.emit(Op::GetIndex { dst: key, on: addr, key: k });
    }

    /// Fails with an argument error unless `0 <= start`, `0 <= count` and `start + count <= length of R(table)`.
    fn table_range_check(&mut self, table: usize, start: usize, count: usize) {
        let (zero, c, end, len, bad, ok) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
        self.int32(zero, 0);
        self.compare(c, Compare::Lt, start, zero);
        self.branch(c, true, bad);
        self.compare(c, Compare::Lt, count, zero);
        self.branch(c, true, bad);
        self.emit(Op::Length { dst: len, src: table });
        self.binary(end, Arith::Add, start, count);
        self.compare(c, Compare::Gt, end, len);
        self.branch(c, false, ok);
        self.bind(bad);
        self.throw_new("System.ArgumentException", SOURCE_TOO_SHORT);
        self.bind(ok);
    }

    pub fn memory_framework(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let ps: Vec<&str> = fw.params.iter().map(String::as_str).collect();
        match (fw.owner.as_str(), fw.name.as_str(), ps.as_slice()) {
            ("System.Buffer", "Memmove", [d, s, _]) if d.starts_with("!!") && s.starts_with("!!") => {
                let (dt, dk, st, sk, cnt) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                self.address_parts(dt, dk, a0);
                self.address_parts(st, sk, a0 + 1);
                self.convert(cnt, a0 + 2, abi::INT32, Narrow::Wrap);
                self.move_run(dt, dk, st, sk, cnt);
            }
            ("System.Array", "Copy", [_, "i4", _, "i4", "i4"] | [_, "i4", _, "i4", "i4", "bool"]) if !fw.has_this => {
                self.null_check(a0);
                self.null_check(a0 + 2);
                self.table_range_check(a0, a0 + 1, a0 + 4);
                self.table_range_check(a0 + 2, a0 + 3, a0 + 4);
                self.move_run(a0 + 2, a0 + 3, a0, a0 + 1, a0 + 4);
            }
            ("System.Array", "Resize", [_, "i4"]) => {
                let t = *fw.targs.first().ok_or("Array.Resize without an element type")?;
                let rep = self.rep_of_type(t)?;
                let (old, len, count, fresh, zero, none, done) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
                self.deref(old, a0);
                self.int32(len, 0);
                self.branch_nil(old, true, none);
                self.emit(Op::Length { dst: len, src: old });
                self.bind(none);
                if let Rep::Struct(st) = rep {
                    self.emit(Op::NewFilled { dst: fresh, count: a0 + 1, fill: Const::Nil });
                    self.fill_array_structs(fresh, a0 + 1, st)?;
                } else {
                    self.emit(Op::NewFilled { dst: fresh, count: a0 + 1, fill: Self::default_const(rep) });
                }
                self.copy(count, len);
                let keep = self.label();
                self.compare(zero, Compare::Gt, len, a0 + 1);
                self.branch(zero, false, keep);
                self.copy(count, a0 + 1);
                self.bind(keep);
                self.int32(zero, 0);
                self.branch_nil(old, true, done);
                self.move_run(fresh, zero, old, zero, count);
                self.bind(done);
                self.store_through(a0, fresh);
            }
            ("System.Collections.Generic.List`1", "CopyTo", [p]) | ("System.Collections.Generic.List`1", "CopyTo", [p, "i4"]) if p.ends_with("[]") => {
                let (zero, len, at) = (self.tmp(1), self.tmp(1), self.tmp(1));
                self.int32(zero, 0);
                self.emit(Op::Length { dst: len, src: a0 });
                if n == 2 { self.copy(at, a0 + 2); } else { self.copy(at, zero); }
                self.null_check(a0 + 1);
                self.table_range_check(a0 + 1, at, len);
                self.move_run(a0 + 1, at, a0, zero, len);
            }
            ("System.Runtime.CompilerServices.RuntimeHelpers", "EnsureSufficientExecutionStack", []) => {}
            ("System.String", "Intern", ["string"]) => {}
            ("System.String", "IsInterned", ["string"]) => {}
            ("System.Environment", "get_ProcessorCount", []) | ("System.Environment", "GetProcessorCount", []) => self.int32(a0, 1),
            ("System.HashCode", "GenerateGlobalSeed", []) => self.int32(a0, 0x2545_F491),
            ("System.Marvin", "GenerateSeed", []) => self.constant(a0, Const::Int(0x2545_F491_4F6C_DD1D)),
            _ => return Ok(false),
        }
        Ok(true)
    }
}
