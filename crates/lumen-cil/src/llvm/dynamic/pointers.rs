//! Pointers and reinterpreted memory over the runtime's memory references: `stackalloc` and
//! `Marshal.AllocHGlobal` blocks, pointers into arrays, strings and variables, `MemoryMarshal`,
//! `Unsafe` and the raw reads and writes of `Marshal`.
//!
//! A pointer is a memory reference: a byte position in a buffer or in a list of numbers whose
//! element kind is known. The element address of a list, `[list, index]`, becomes one when it is
//! converted to a pointer.
use super::calls::Fw;
use super::span::{ARRAY, LENGTH, START};
use super::tx::{Rep, Tx};
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::Intrinsic as I;
use lumen_vm::ir::{Arith, Const, Narrow, Op};


const BYTE: i32 = abi::ELEM_U8 as i32;

/// The `ELEM_*` code of the elements a representation is stored as.
pub(super) fn elem_code(rep: Rep) -> Option<i32> {
    Some(match rep {
        Rep::I1 => abi::ELEM_I8,
        Rep::U1 | Rep::Bool => abi::ELEM_U8,
        Rep::I2 => abi::ELEM_I16,
        Rep::U2 | Rep::Char => abi::ELEM_U16,
        Rep::I4 => abi::ELEM_I32,
        Rep::U4 => abi::ELEM_U32,
        Rep::R4 => abi::ELEM_F32,
        Rep::R8 => abi::ELEM_F64,
        Rep::I8 | Rep::N => abi::ELEM_I64,
        Rep::U8 => abi::ELEM_U64,
        _ => return None,
    } as i32)
}

pub(super) fn code_size(code: i32) -> i32 {
    match code as u32 {
        abi::ELEM_I8 | abi::ELEM_U8 | abi::ELEM_U8_CLAMPED => 1,
        abi::ELEM_I16 | abi::ELEM_U16 | abi::ELEM_F16 => 2,
        abi::ELEM_I32 | abi::ELEM_U32 | abi::ELEM_F32 => 4,
        _ => 8,
    }
}

fn canonical_rep(name: &str) -> Option<Rep> {
    Some(match name {
        "bool" => Rep::Bool,
        "char" => Rep::Char,
        "i1" => Rep::I1,
        "u1" => Rep::U1,
        "i2" => Rep::I2,
        "u2" => Rep::U2,
        "i4" => Rep::I4,
        "u4" => Rep::U4,
        "i8" => Rep::I8,
        "u8" => Rep::U8,
        "r4" => Rep::R4,
        "r8" => Rep::R8,
        _ => return None,
    })
}

impl<'g, 'r> Tx<'g, 'r> {
    pub(super) fn mem_new(&mut self, dst: usize, bytes: usize, code: Option<i32>) {
        let p = self.tmp(2);
        self.copy(p, bytes);
        match code {
            Some(c) => self.int32(p + 1, c),
            None => self.constant(p + 1, Const::Nil),
        }
        self.library(dst, I::MemNew, [p, p + 1]);
    }

    /// `R(dst)` = memory at byte `R(offset)` of `R(backing)`, read as `code` elements, `count` of them
    /// when `count` is given. `stored` is the element code of a list backing.
    pub(super) fn mem_of(&mut self, dst: usize, backing: usize, offset: usize, code: i32, stored: Option<i32>, count: Option<usize>) {
        let p = self.tmp(5);
        self.copy(p, backing);
        self.copy(p + 1, offset);
        self.int32(p + 2, code);
        match stored {
            Some(s) => self.int32(p + 3, s),
            None => self.constant(p + 3, Const::Nil),
        }
        match count {
            Some(c) => self.copy(p + 4, c),
            None => self.constant(p + 4, Const::Nil),
        }
        self.library(dst, I::MemOf, [p, p + 1, p + 2, p + 3, p + 4]);
    }

    /// `R(dst)` = the address in `R(addr)` as a pointer whose elements are `rep`.
    pub(super) fn mem_from_address(&mut self, dst: usize, addr: usize, view: Option<i32>, stored: Option<i32>) {
        let p = self.tmp(3);
        self.copy(p, addr);
        match view {
            Some(c) => self.int32(p + 1, c),
            None => self.constant(p + 1, Const::Nil),
        }
        match stored {
            Some(c) => self.int32(p + 2, c),
            None => self.constant(p + 2, Const::Nil),
        }
        self.library(dst, I::MemFromAddress, [p, p + 1, p + 2]);
    }

    pub(super) fn mem_cast(&mut self, dst: usize, mem: usize, code: i32) {
        let p = self.tmp(2);
        self.copy(p, mem);
        self.int32(p + 1, code);
        self.library(dst, I::MemCast, [p, p + 1]);
    }

    /// `R(dst)` = the element address `R(addr)` moved by `R(count)` elements of `size` bytes.
    fn shift_address(&mut self, dst: usize, addr: usize, count: usize, size: i32) {
        let (list, pair, end, flag) = (self.tmp(1), self.label(), self.label(), self.tmp(1));
        self.library(flag, I::IsList, [addr]);
        self.branch(flag, true, pair);
        let bytes = self.tmp(1);
        self.binary(bytes, Arith::Mul, count, Const::Int32(size));
        self.binary(dst, Arith::Add, addr, bytes);
        self.jump(end);
        self.bind(pair);
        let (k, table, key) = (self.tmp(1), self.tmp(1), self.tmp(1));
        self.int32(k, 0);
        self.emit(Op::GetIndex { dst: table, on: addr, key: k });
        self.int32(k, 1);
        self.emit(Op::GetIndex { dst: key, on: addr, key: k });
        self.binary(key, Arith::Add, key, count);
        self.pair(list, table, key);
        self.copy(dst, list);
        self.bind(end);
    }

    /// A span of `count` elements over the memory `R(mem)`.
    fn span_over(&mut self, dst: usize, mem: usize, count: usize) {
        let zero = self.tmp(1);
        self.int32(zero, 0);
        self.span_make(dst, mem, zero, count);
    }

    pub fn pointer_framework(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let (owner, name) = (fw.owner.as_str(), fw.name.as_str());
        let first = |tx: &mut Self, i: usize| -> Result<(Rep, i32), String> {
            let t = *fw.targs.get(i).ok_or_else(|| format!("{owner}::{name} without an element type"))?;
            let rep = tx.rep_of_type(t)?;
            let code = elem_code(rep).ok_or_else(|| format!("{owner}::{name}: elements of this type have no memory layout"))?;
            Ok((rep, code))
        };
        match (owner, name) {
            ("System.Runtime.InteropServices.MemoryMarshal", "AsBytes") => {
                let (_, code) = first(self, 0)?;
                let size = code_size(code);
                let (arr, start, len, off, count, mem) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                self.span_part(arr, a0, ARRAY);
                self.span_part(start, a0, START);
                self.span_part(len, a0, LENGTH);
                self.binary(off, Arith::Mul, start, Const::Int32(size));
                self.binary(count, Arith::Mul, len, Const::Int32(size));
                self.mem_of(mem, arr, off, BYTE, Some(code), Some(count));
                self.span_over(a0, mem, count);
            }
            ("System.Runtime.InteropServices.MemoryMarshal", "Cast") => {
                let ((_, from), (_, to)) = (first(self, 0)?, first(self, 1)?);
                let (arr, start, len, off, bytes, count, mem) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
                self.span_part(arr, a0, ARRAY);
                self.span_part(start, a0, START);
                self.span_part(len, a0, LENGTH);
                self.binary(off, Arith::Mul, start, Const::Int32(code_size(from)));
                self.binary(bytes, Arith::Mul, len, Const::Int32(code_size(from)));
                self.binary(count, Arith::Div, bytes, Const::Int32(code_size(to)));
                self.mem_of(mem, arr, off, to, Some(from), Some(count));
                self.span_over(a0, mem, count);
            }
            ("System.Runtime.InteropServices.MemoryMarshal", "GetReference") => {
                let (_, code) = first(self, 0)?;
                let (arr, start, pair, mem, plain, end, flag) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label(), self.tmp(1));
                self.span_part(arr, a0, ARRAY);
                self.span_part(start, a0, START);
                self.library(flag, I::IsList, [arr]);
                self.branch(flag, true, plain);
                self.shift_address(mem, arr, start, code_size(code));
                self.copy(a0, mem);
                self.jump(end);
                self.bind(plain);
                self.pair(pair, arr, start);
                self.copy(a0, pair);
                self.bind(end);
                self.pending_elem = canonical_rep_of(code);
            }
            ("System.Runtime.InteropServices.MemoryMarshal", "GetArrayDataReference") => {
                let (_, code) = first(self, 0)?;
                let (zero, pair) = (self.tmp(1), self.tmp(1));
                self.int32(zero, 0);
                self.pair(pair, a0, zero);
                self.copy(a0, pair);
                self.pending_elem = canonical_rep_of(code);
            }
            ("System.Runtime.InteropServices.MemoryMarshal", "CreateSpan" | "CreateReadOnlySpan") => {
                let (_, code) = first(self, 0)?;
                let (flag, list, mem, zero, span, end) = (self.tmp(1), self.label(), self.tmp(1), self.tmp(1), self.tmp(1), self.label());
                let (table, key, k) = (self.tmp(1), self.tmp(1), self.tmp(1));
                self.library(flag, I::IsList, [a0]);
                self.branch(flag, true, list);
                self.copy(mem, a0);
                self.int32(zero, 0);
                self.span_make(span, mem, zero, a0 + 1);
                self.copy(a0, span);
                self.jump(end);
                self.bind(list);
                self.int32(k, 0);
                self.emit(Op::GetIndex { dst: table, on: a0, key: k });
                self.int32(k, 1);
                self.emit(Op::GetIndex { dst: key, on: a0, key: k });
                self.span_make(span, table, key, a0 + 1);
                self.copy(a0, span);
                self.bind(end);
                let _ = code;
            }
            ("System.Runtime.CompilerServices.Unsafe", "As") if fw.targs.len() == 2 => {
                let ((_, from), (_, to)) = (first(self, 0)?, first(self, 1)?);
                self.mem_from_address(a0, a0, Some(to), Some(from));
            }
            ("System.Runtime.CompilerServices.Unsafe", "As" | "AsRef" | "AsPointer" | "AsRef`1") if n == 1 => {}
            ("System.Runtime.CompilerServices.Unsafe", "Add" | "Subtract") if n == 2 => {
                let (_, code) = first(self, 0)?;
                if name == "Subtract" { self.binary(a0 + 1, Arith::Mul, a0 + 1, Const::Int32(-1)); }
                let d = self.tmp(1);
                self.shift_address(d, a0, a0 + 1, code_size(code));
                self.copy(a0, d);
                self.pending_elem = canonical_rep_of(code);
            }
            ("System.Runtime.CompilerServices.Unsafe", "SizeOf") => {
                let t = *fw.targs.first().ok_or("Unsafe.SizeOf without a type")?;
                let size = self.size_in_bytes(t)?;
                self.int32(a0, size);
            }
            ("System.Runtime.CompilerServices.Unsafe", "ReadUnaligned" | "Read") if n == 1 => {
                let (_, code) = first(self, 0)?;
                let mem = self.tmp(1);
                self.mem_from_address(mem, a0, Some(code), Some(BYTE));
                let p = self.tmp(2);
                self.copy(p, mem);
                self.int32(p + 1, code);
                self.library(a0, I::MemLoad, [p, p + 1]);
            }
            ("System.Runtime.CompilerServices.Unsafe", "WriteUnaligned" | "Write") if n == 2 => {
                let (_, code) = first(self, 0)?;
                let mem = self.tmp(1);
                self.mem_from_address(mem, a0, Some(code), Some(BYTE));
                let p = self.tmp(3);
                self.copy(p, mem);
                self.int32(p + 1, code);
                self.copy(p + 2, a0 + 1);
                self.library(a0, I::MemStore, [p, p + 1, p + 2]);
            }
            ("System.String", "GetPinnableReference") => {
                let (arr, last, zero, pair) = (self.tmp(1), self.tmp(2), self.tmp(1), self.tmp(1));
                self.text_to_array(arr, a0);
                self.copy(last, arr);
                self.int32(last + 1, 0);
                self.library(zero, I::ListPush, [last, last + 1]);
                self.int32(zero, 0);
                self.pair(pair, arr, zero);
                self.copy(a0, pair);
                self.pending_elem = Some(Rep::Char);
            }
            ("System.Span`1" | "System.ReadOnlySpan`1", "GetPinnableReference") => {
                let (_, code) = first(self, 0)?;
                let (arr, start, pair) = (self.tmp(1), self.tmp(1), self.tmp(1));
                self.span_part(arr, a0, ARRAY);
                self.span_part(start, a0, START);
                self.pair(pair, arr, start);
                self.copy(a0, pair);
                self.pending_elem = canonical_rep_of(code);
            }
            ("System.Runtime.InteropServices.Marshal", "AllocHGlobal" | "AllocCoTaskMem") => {
                self.convert(a0, a0, abi::INT32, Narrow::Wrap);
                let d = self.tmp(1);
                self.mem_new(d, a0, None);
                self.copy(a0, d);
            }
            ("System.Runtime.InteropServices.Marshal", "FreeHGlobal" | "FreeCoTaskMem") => {}
            ("System.Runtime.InteropServices.Marshal", "ReadByte" | "ReadInt16" | "ReadInt32" | "ReadInt64" | "ReadIntPtr") if n <= 2 => {
                let code = match name { "ReadByte" => abi::ELEM_U8, "ReadInt16" => abi::ELEM_I16, "ReadInt32" => abi::ELEM_I32, _ => abi::ELEM_I64 } as i32;
                let p = self.tmp(3);
                self.copy(p, a0);
                self.int32(p + 1, code);
                if n == 2 { self.copy(p + 2, a0 + 1); } else { self.constant(p + 2, Const::Nil); }
                self.library(a0, I::MemLoad, [p, p + 1, p + 2]);
            }
            ("System.Runtime.InteropServices.Marshal", "WriteByte" | "WriteInt16" | "WriteInt32" | "WriteInt64" | "WriteIntPtr") if n == 2 || n == 3 => {
                let code = match name { "WriteByte" => abi::ELEM_U8, "WriteInt16" => abi::ELEM_I16, "WriteInt32" => abi::ELEM_I32, _ => abi::ELEM_I64 } as i32;
                let p = self.tmp(4);
                self.copy(p, a0);
                self.int32(p + 1, code);
                self.copy(p + 2, a0 + n - 1);
                if n == 3 { self.copy(p + 3, a0 + 1); } else { self.constant(p + 3, Const::Nil); }
                self.library(a0, I::MemStore, [p, p + 1, p + 2, p + 3]);
            }
            ("System.Runtime.InteropServices.Marshal", "Copy") if n == 4 => {
                let first_is_array = fw.params.first().is_some_and(|p| p.ends_with("[]"));
                let array_param = if first_is_array { &fw.params[0] } else { &fw.params[1] };
                let rep = canonical_rep(array_param.trim_end_matches("[]")).ok_or_else(|| format!("Marshal.Copy of {array_param}"))?;
                let code = elem_code(rep).ok_or("Marshal.Copy of this element type")?;
                let size = code_size(code);
                let (array, start, pointer, length) = if first_is_array { (a0, a0 + 1, a0 + 2, a0 + 3) } else { (a0 + 1, a0 + 2, a0, a0 + 3) };
                let (off, bytes, view, p) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(3));
                self.binary(off, Arith::Mul, start, Const::Int32(size));
                self.binary(bytes, Arith::Mul, length, Const::Int32(size));
                self.mem_of(view, array, off, code, Some(code), None);
                let (dst, src) = if first_is_array { (pointer, view) } else { (view, pointer) };
                self.copy(p, dst);
                self.copy(p + 1, src);
                self.copy(p + 2, bytes);
                self.library(a0, I::MemCopy, [p, p + 1, p + 2]);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn size_in_bytes(&mut self, t: crate::types::TypeId) -> Result<i32, String> {
        match self.rep_of_type(t)? {
            Rep::Struct(_) => {
                self.g.rt.ts.ensure_layout(t).map_err(|e| e.to_string())?;
                Ok(self.g.rt.ts.ty(t).obj.size.get() as i32)
            }
            rep => elem_code(rep).map(code_size).ok_or_else(|| "size of a reference type".to_string()),
        }
    }
}

fn canonical_rep_of(code: i32) -> Option<Rep> {
    Some(match code as u32 {
        abi::ELEM_I8 => Rep::I1,
        abi::ELEM_U8 | abi::ELEM_U8_CLAMPED => Rep::U1,
        abi::ELEM_I16 => Rep::I2,
        abi::ELEM_U16 => Rep::U2,
        abi::ELEM_I32 => Rep::I4,
        abi::ELEM_U32 => Rep::U4,
        abi::ELEM_F32 => Rep::R4,
        abi::ELEM_F64 => Rep::R8,
        abi::ELEM_I64 => Rep::I8,
        abi::ELEM_U64 => Rep::U8,
        _ => return None,
    })
}
