//! Calls the translator replaces: `System.Runtime.CompilerServices.Unsafe` and the type-shape
//! queries of `RuntimeHelpers`. They act on managed pointers, which are raw addresses, so each is
//! a few register ops over the same memory the value-type ops use.

use super::objects::kind_of_store;
use super::valuetypes::Cls;
use super::*;
use crate::extops::{AOp, Cond};
use crate::types::{MethodId, Store, TypeId};
use crate::objects::field_aux;

const UNSAFE: &str = "System.Runtime.CompilerServices.Unsafe";
const MARSHAL: &str = "System.Runtime.InteropServices.MemoryMarshal";
const INTERLOCKED: &str = "System.Threading.Interlocked";
const BUFFER: &str = "System.Buffer";
const HELPERS: &str = "System.Runtime.CompilerServices.RuntimeHelpers";

impl Translator<'_> {
    fn size_and_refs(&mut self, t: TypeId) -> Result<(u32, bool)> {
        Ok(match self.class_of_type(t)? {
            Cls::Struct(s) => {
                let td = self.rt.ts.ty(s);
                (td.obj.size.get(), td.obj.has_refs.get())
            }
            Cls::Scalar(st) => (st.size() as u32, st == Store::Ref),
        })
    }

    /// Whether the method being translated is a static `System.Array.Copy*` that takes the source
    /// array first.
    fn in_array_copy(&self) -> bool {
        let md = self.rt.ts.method(self.mid);
        md.is_static() && md.name.starts_with("Copy") && &*self.rt.ts.ty(md.owner).name == "System.Array" && md.sig().params.len() >= 3
    }

    fn push_const_i4(&mut self, v: i32) -> Result<()> {
        let r = self.push_slot(Kind::I4)?;
        self.load_number(r, Value::i4(v));
        Ok(())
    }

    /// `ptr + n * size` (or `-`), `n` a register of integer kind.
    fn scaled_offset(&mut self, size: u32, op: AOp) -> Result<()> {
        let (eo, off) = self.pop()?;
        let (ep, p) = self.pop()?;
        let distance = eo.kind;
        let (w, w2) = (self.reg(self.w)?, self.reg(self.w + 1)?);
        self.max_window = self.max_window.max(2);
        let off = if size == 1 {
            off
        } else {
            self.load_number(w, Value::i4(size as i32));
            self.ext2(extops::ARITH, w2, off, w, extops::with_kinds(AOp::Mul as u32, distance.tag(), Kind::I4.tag()));
            w2
        };
        let dst = self.push_slot(Kind::Ptr)?;
        self.ext2(extops::ARITH, dst, p, off, extops::with_kinds(op as u32, ep.kind.tag(), distance.tag()));
        Ok(())
    }

    pub(super) fn compare_top(&mut self, c: Cond) -> Result<()> {
        let (ey, y) = self.pop()?;
        let (ex, x) = self.pop()?;
        let dst = self.push_slot(Kind::I4)?;
        self.ext2(extops::CMP, dst, x, y, extops::with_kinds(c as u32, ex.kind.tag(), ey.kind.tag()));
        Ok(())
    }

    /// Numeric intrinsics below have homogeneous argument types. Check
    /// every operand before emitting anything so fallback still has the
    /// original stack if a signature is incompatible.
    fn numeric_inputs(&self, n: usize, expected: Kind) -> bool {
        let Some(start) = self.stack.len().checked_sub(n) else { return false };
        self.stack[start..].iter().all(|e| {
            e.kind == expected || (e.kind.is_float() && expected.is_float())
                || (expected.is_int() && (e.kind.is_int() || e.kind == Kind::Ptr))
        })
    }

    fn pop_numeric(&mut self, kind: Kind) -> Result<u8> {
        self.normalize_slot(kind, None)?;
        Ok(self.pop()?.1)
    }

    // Lower exact framework overloads only. For example, integer Abs must keep
    // throwing on MinValue, and unsigned Min/Max have different ordering.
    fn numeric_intrinsic(&mut self, m: MethodId) -> Result<bool> {
        use SigType::*;
        let md = self.rt.ts.method(m);
        if !md.is_static() || !self.rt.ts.is_framework(md.asm) {
            return Ok(false);
        }
        let sig = md.sig();
        let mut math = 0;
        let (op, kind) = match (&*self.rt.ts.ty(md.owner).name, md.name, sig.params.as_slice(), &sig.ret) {
            ("System.Single", "MultiplyAddEstimate", [R4, R4, R4], R4)
            | ("System.Double", "MultiplyAddEstimate", [R8, R8, R8], R8) => {
                // CoreLib's portable implementation uses separate operations.
                // Its CoreCLR body recursively calls the named intrinsic.
                let (kind, mul, add) = if sig.ret == R4 {
                    (Kind::R4, Op::MulF32, Op::AddF32)
                } else {
                    (Kind::R8, Op::MulF64, Op::AddF64)
                };
                if !self.numeric_inputs(3, kind) {
                    return Ok(false);
                }
                let z = self.pop_numeric(kind)?;
                let y = self.pop_numeric(kind)?;
                let x = self.pop_numeric(kind)?;
                let dst = self.push_slot(kind)?;
                self.abc(mul, dst, x, y);
                self.abc(add, dst, dst, z);
                return Ok(true);
            }
            ("System.Math" | "System.MathF", "Abs", [R4], R4) => (AOp::Abs, Kind::R4),
            ("System.Math", "Abs", [R8], R8) => (AOp::Abs, Kind::R8),
            ("System.Math" | "System.MathF", "Min" | "Max", [x, y], ret) if x == y && x == ret => {
                let k = match x {
                    R4 => Kind::R4,
                    R8 => Kind::R8,
                    I4 => Kind::I4,
                    I8 => Kind::I8,
                    _ => return Ok(false),
                };
                (if md.name == "Min" { AOp::Min } else { AOp::Max }, k)
            }
            ("System.Math", name, [R8], R8) | ("System.MathF", name, [R4], R4) => {
                let Some(k) = crate::arith::MATH.iter().position(|f| f.name == name) else { return Ok(false) };
                math = (k as u32) << 8;
                (AOp::Math, if sig.ret == R4 { Kind::R4 } else { Kind::R8 })
            }
            ("System.Single", "IsNaN", [R4], Bool) | ("System.Double", "IsNaN", [R8], Bool) => (AOp::IsNaN, Kind::I4),
            ("System.BitConverter", "SingleToInt32Bits" | "SingleToUInt32Bits", [R4], I4 | U4) => (AOp::ToBits, Kind::I4),
            ("System.BitConverter", "DoubleToInt64Bits" | "DoubleToUInt64Bits", [R8], I8 | U8) => (AOp::ToBits, Kind::I8),
            ("System.BitConverter", "Int32BitsToSingle" | "UInt32BitsToSingle", [I4 | U4], R4) => (AOp::FromBits, Kind::R4),
            ("System.BitConverter", "Int64BitsToDouble" | "UInt64BitsToDouble", [I8 | U8], R8) => (AOp::FromBits, Kind::R8),
            _ => return Ok(false),
        };
        let input = match sig.params.first() {
            Some(R4) => Kind::R4,
            Some(R8) => Kind::R8,
            Some(I4 | U4) => Kind::I4,
            Some(I8 | U8) => Kind::I8,
            _ => return Ok(false),
        };
        if !self.numeric_inputs(sig.params.len(), input) {
            return Ok(false);
        }
        let (y, ky) = if op.is_unary() { (0, None) } else { (self.pop_numeric(input)?, input.tag()) };
        let x = self.pop_numeric(input)?;
        let dst = self.push_slot(kind)?;
        self.ext2(extops::ARITH, dst, x, y, extops::with_kinds(op as u32 | math, input.tag(), ky));
        Ok(true)
    }

    /// Replace the call of `m` when it is an intrinsic; `false` leaves the call to the caller.
    pub(super) fn try_intrinsic(&mut self, m: MethodId) -> Result<bool> {
        if self.numeric_intrinsic(m)? || self.vector_intrinsic(m)? {
            return Ok(true);
        }
        let (asm, owner, name) = {
            let md = self.rt.ts.method(m);
            (md.asm, self.rt.ts.ty(md.owner).name.clone(), md.name)
        };
        let targs: Vec<TypeId> = self.rt.ts.method_inst(m).map(|mi| mi.args.method.clone()).unwrap_or_default();
        match (&*owner, name) {
            // The CoreLib implementation recursively calls the JIT intrinsic for primitive targets.
            ("System.Single" | "System.Double", "ConvertToIntegerNative" | "ConvertToInteger")
                if targs.len() == 1 && self.rt.ts.is_framework(asm) => {
                use crate::extops::conv;
                use crate::types::Prim;
                let (flags, kind) = match self.rt.ts.prim_of_type(targs[0]) {
                    Some(Prim::I4) => (conv::I4, Kind::I4),
                    Some(Prim::U4) => (conv::U4, Kind::I4),
                    Some(Prim::I8) => (conv::I8, Kind::I8),
                    Some(Prim::U8) => (conv::U8, Kind::I8),
                    Some(Prim::IntPtr) => (conv::I, Kind::NI),
                    Some(Prim::UIntPtr) => (conv::U, Kind::NI),
                    _ => return Ok(false),
                };
                let input = if &*owner == "System.Single" { Kind::R4 } else { Kind::R8 };
                if !self.numeric_inputs(1, input) {
                    return Ok(false);
                }
                self.normalize_slot(input, None)?;
                self.convert(flags, kind)?;
            }
            (HELPERS, "IsReferenceOrContainsReferences") if targs.len() == 1 => {
                let (_, refs) = self.size_and_refs(targs[0])?;
                self.push_const_i4(refs as i32)?;
            }
            (HELPERS, "EnumEquals" | "EnumCompareTo") if targs.len() == 1 => return self.enum_intrinsic(m, targs[0]),
            (HELPERS, "IsBitwiseEquatable") if targs.len() == 1 => {
                let bitwise = match self.rt.ts.prim_of_type(targs[0]) {
                    Some(p) => !matches!(p, crate::types::Prim::R4 | crate::types::Prim::R8),
                    None => false,
                };
                self.push_const_i4(bitwise as i32)?;
            }
            ("System.Buffer", "Memmove") if targs.len() == 1 => {
                if !self.size_and_refs(targs[0])?.1 {
                    return Ok(false);
                }
                let desc = match self.class_of_type(targs[0])? {
                    Cls::Struct(t) => t,
                    Cls::Scalar(st) => {
                        let refs: &[u32] = if st == Store::Ref { &[0] } else { &[] };
                        self.rt.ts.frame_type(st.size() as u32, refs)
                    }
                };
                let (_en, n) = self.pop()?;
                let (_es, src) = self.pop()?;
                let (_ed, dst) = self.pop()?;
                self.ext2(extops::COPY, dst, src, n, extops::ELEMS | desc.0);
                self.last_def = None;
            }
            (MARSHAL, "GetArrayDataReference") if targs.len() == 1 => {
                let (e, arr) = self.pop()?;
                self.pin(e, arr);
                let dst = self.push_slot(Kind::Ptr)?;
                self.ext2(extops::ADDR, dst, arr, 0, field_aux(16, Store::NInt, false).ok_or("array data offset")?);
            }
            (BUFFER, "Memmove") if targs.len() == 1 => {
                let (_, refs) = self.size_and_refs(targs[0])?;
                if !refs {
                    return Ok(false);
                }
                let func = self.rt.icall_value("System.Buffer::MemmoveRefs").ok_or("Buffer.MemmoveRefs")?;
                let mut args = Vec::with_capacity(3);
                for _ in 0..3 {
                    args.push(self.pop()?.1);
                }
                args.reverse();
                self.max_window = self.max_window.max(6);
                let w = self.reg(self.w)?;
                for (j, r) in args.iter().enumerate() {
                    let slot = self.reg(self.w + 1 + j)?;
                    self.b.abc(Op::Move, slot, *r, 0);
                }
                let id = self.reg(self.w + 4)?;
                self.load_const(id, Const::TypeId(targs[0]), Value::i4(targs[0].0 as i32));
                self.load_const(w, Const::Icall("System.Buffer::MemmoveRefs".into()), func);
                self.b.abc(Op::Call, w, 5, 1);
                self.last_def = None;
            }
            (BUFFER, "BulkMoveWithWriteBarrier") if self.in_array_copy() => {
                let func = self.rt.icall_value("System.Array::BulkMoveRefs").ok_or("Array.BulkMoveRefs")?;
                let mut args = Vec::with_capacity(3);
                for _ in 0..3 {
                    args.push(self.pop()?.1);
                }
                args.reverse();
                self.max_window = self.max_window.max(6);
                let w = self.reg(self.w)?;
                for (j, r) in args.iter().enumerate() {
                    let slot = self.reg(self.w + 1 + j)?;
                    self.b.abc(Op::Move, slot, *r, 0);
                }
                let array = self.reg(self.w + 4)?;
                let src_array = self.arg_reg(0)?;
                self.b.abc(Op::Move, array, src_array, 0);
                self.load_const(w, Const::Icall("System.Array::BulkMoveRefs".into()), func);
                self.b.abc(Op::Call, w, 5, 1);
                self.last_def = None;
            }
            ("System.Enum", "HasFlag") => return self.has_flag(),
            (INTERLOCKED, "CompareExchange" | "Exchange" | "Increment" | "Decrement" | "Add") => return self.interlocked(m, name, &targs),
            (UNSAFE, _) if asm == self.rt.ts.corelib_asm()? => return self.unsafe_intrinsic(name, &targs),
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// `value.HasFlag(flag)` of two values of one enum type: `(value & flag) == flag`, no boxes.
    fn has_flag(&mut self) -> Result<bool> {
        let &[.., Ent { boxed: Some((tx, kx)), .. }, Ent { boxed: Some((ty, ky)), .. }] = &self.stack[..] else { return Ok(false) };
        if tx != ty || kx != ky || !kx.is_int() || self.rt.ts.ty(tx).kind != crate::types::TypeKind::Enum {
            return Ok(false);
        }
        let (_, flag) = self.pop_plain()?;
        let (_, value) = self.pop_plain()?;
        let dst = self.push_slot(Kind::I4)?;
        self.ext2(extops::ARITH, dst, value, flag, extops::with_kinds(AOp::And as u32, kx.tag(), kx.tag()));
        self.ext2(extops::CMP, dst, dst, flag, extops::with_kinds(Cond::Eq as u32, kx.tag(), kx.tag()));
        Ok(true)
    }

    /// `Interlocked` over a location: nothing runs in parallel, so each is one read-modify-write op.
    fn interlocked(&mut self, m: MethodId, name: &str, targs: &[TypeId]) -> Result<bool> {
        let (sig, asm) = {
            let md = self.rt.ts.method(m);
            (md.sig().clone(), md.asm)
        };
        let elem = match (targs.first(), sig.params.first()) {
            (Some(&t), _) => t,
            (None, Some(crate::metadata::SigType::ByRef(inner) | crate::metadata::SigType::Ptr(inner))) => self.sig_type(asm, inner)?,
            _ => return Ok(false),
        };
        let Cls::Scalar(st) = self.class_of_type(elem)? else { return Ok(false) };
        let kind = kind_of_store(st).ok_or("interlocked kind")?;
        let flag = match name {
            "CompareExchange" => extops::ATOMIC_CAS,
            "Exchange" => extops::ATOMIC_XCHG,
            _ => extops::ATOMIC_ADD,
        };
        let operands = match name {
            "CompareExchange" => 2,
            "Exchange" | "Add" => 1,
            _ => 0,
        };
        let mut regs = Vec::new();
        for _ in 0..operands {
            regs.push(self.pop()?);
        }
        regs.reverse();
        let (_el, loc) = self.pop()?;
        let operand = if operands == 0 {
            let w = self.reg(self.w)?;
            let delta = if name == "Increment" { 1 } else { -1 };
            self.load_number(w, if kind == Kind::I8 { Value::I8(delta) } else { Value::i4(delta as i32) });
            w
        } else {
            self.operand_range(1, &mut regs)?
        };
        let dst = self.push_slot(kind)?;
        self.ext2(extops::LDIND, dst, loc, operand, st as u32 | flag);
        self.last_def = None;
        for r in regs {
            self.release_popped(r);
        }
        Ok(true)
    }

    fn unsafe_intrinsic(&mut self, name: &str, targs: &[TypeId]) -> Result<bool> {
        let t0 = targs.first().copied();
        match name {
            "SizeOf" => {
                let (size, _) = self.size_and_refs(t0.ok_or("SizeOf without a type")?)?;
                self.push_const_i4(size as i32)?;
            }
            "As" | "AsRef" | "AsPointer" => {
                let (_e, r) = self.pop()?;
                let kind = if name == "As" && targs.len() == 1 { Kind::Ref } else { Kind::Ptr };
                let dst = self.push_slot(kind)?;
                self.mov(dst, r);
            }
            "Add" | "Subtract" => {
                let (size, _) = self.size_and_refs(t0.ok_or("Add without a type")?)?;
                self.scaled_offset(size, if name == "Add" { AOp::Add } else { AOp::Sub })?;
            }
            "AddByteOffset" => self.scaled_offset(1, AOp::Add)?,
            "SubtractByteOffset" => self.scaled_offset(1, AOp::Sub)?,
            "ByteOffset" => {
                let (et, target) = self.pop()?;
                let (eo, origin) = self.pop()?;
                let dst = self.push_slot(Kind::NI)?;
                self.ext2(extops::ARITH, dst, target, origin, extops::with_kinds(AOp::Sub as u32, et.kind.tag(), eo.kind.tag()));
            }
            "AreSame" => self.compare_top(Cond::Eq)?,
            "IsAddressLessThan" => self.compare_top(Cond::LtUn)?,
            "IsAddressGreaterThan" => self.compare_top(Cond::GtUn)?,
            "NullRef" => {
                let r = self.push_slot(Kind::Ptr)?;
                self.load_number(r, Value::Ptr(0));
            }
            "IsNullRef" => {
                let (e, p) = self.pop()?;
                let w = self.reg(self.w)?;
                self.load_number(w, Value::NInt(0));
                let dst = self.push_slot(Kind::I4)?;
                self.ext2(extops::CMP, dst, p, w, extops::with_kinds(Cond::Eq as u32, e.kind.tag(), Kind::NI.tag()));
            }
            "SkipInit" => {
                self.pop()?;
            }
            "Read" | "ReadUnaligned" => {
                let (_e, p) = self.pop()?;
                match self.class_of_type(t0.ok_or("Read without a type")?)? {
                    Cls::Struct(t) => self.push_copy_of(p, t)?,
                    Cls::Scalar(st) => {
                        let dst = self.push_slot(kind_of_store(st).ok_or("read kind")?)?;
                        self.ext2(extops::LDIND, dst, p, 0, st as u32);
                    }
                }
            }
            "Write" | "WriteUnaligned" => {
                let (_ev, v) = self.pop()?;
                let (_ep, p) = self.pop()?;
                match self.class_of_type(t0.ok_or("Write without a type")?)? {
                    Cls::Struct(t) => self.ext2(extops::COPY, p, v, 0, t.0),
                    Cls::Scalar(st) => self.ext2(extops::STIND, p, v, 0, st as u32),
                }
                self.last_def = None;
            }
            "Copy" => {
                let (_es, src) = self.pop()?;
                let (_ed, dst) = self.pop()?;
                match self.class_of_type(t0.ok_or("Copy without a type")?)? {
                    Cls::Struct(t) => self.ext2(extops::COPY, dst, src, 0, t.0),
                    Cls::Scalar(st) => {
                        let w = self.reg(self.w)?;
                        self.ext2(extops::LDIND, w, src, 0, st as u32);
                        self.ext2(extops::STIND, dst, w, 0, st as u32);
                    }
                }
                self.last_def = None;
            }
            "CopyBlock" | "CopyBlockUnaligned" => self.block_copy()?,
            "InitBlock" | "InitBlockUnaligned" => self.block_init()?,
            "Unbox" if targs.len() == 1 => self.unbox_address(targs[0])?,
            "BitCast" => return self.bit_cast(targs),
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub(super) fn block_copy(&mut self) -> Result<()> {
        let (_en, n) = self.pop()?;
        let (_es, src) = self.pop()?;
        let (_ed, dst) = self.pop()?;
        self.ext2(extops::COPY, dst, src, n, extops::BLOCK);
        self.last_def = None;
        Ok(())
    }

    pub(super) fn block_init(&mut self) -> Result<()> {
        let (_en, n) = self.pop()?;
        let (_ev, v) = self.pop()?;
        let (_ed, dst) = self.pop()?;
        self.ext2(extops::ZERO, dst, v, n, extops::BLOCK);
        self.last_def = None;
        Ok(())
    }

    /// Reinterpret a value without spilling it to a second, untyped
    /// scratch slot. Invalid casts must run CoreLib's checked IL so the
    /// caller can catch NotSupportedException at the original call site.
    fn bit_cast(&mut self, targs: &[TypeId]) -> Result<bool> {
        let &[from, to] = targs else { return Ok(false) };
        if !self.rt.ts.is_value_type(from) || !self.rt.ts.is_value_type(to) {
            return Ok(false);
        }
        let (size, from_refs) = self.size_and_refs(from)?;
        let (target_size, to_refs) = self.size_and_refs(to)?;
        if size != target_size {
            return Ok(false);
        }
        if (from_refs || to_refs) && self.rt.ts.ty(from).mt.ref_offsets() != self.rt.ts.ty(to).mt.ref_offsets() {
            return Err("cannot bitcast across different managed reference layouts".into());
        }
        let (source, target) = (self.class_of_type(from)?, self.class_of_type(to)?);
        if let Cls::Scalar(st) = source {
            // A bitcast observes the bytes of TFrom. Apply the argument
            // conversion even for BitCast<T,T> and promoted structs.
            // For equal-width small integers one truncation followed by
            // extension as TTo suffices, even for an ldind of the other sign.
            let narrow = match target {
                Cls::Scalar(dst) => Self::narrow_store(dst),
                Cls::Struct(_) => None,
            };
            self.normalize_slot(kind_of_store(st).ok_or("bitcast source kind")?, narrow)?;
        }
        match (source, target) {
            (Cls::Struct(_), Cls::Struct(t)) => {
                let (_, src) = self.pop()?;
                self.push_copy_of(src, t)?;
            }
            (Cls::Struct(_), Cls::Scalar(st)) => {
                let (_, src) = self.pop()?;
                let dst = self.push_slot(kind_of_store(st).ok_or("bitcast kind")?)?;
                self.ext2(extops::LDIND, dst, src, 0, st as u32);
            }
            (Cls::Scalar(st), Cls::Struct(t)) => {
                let (_, src) = self.pop()?;
                let (dst, src) = self.temp_for_source(src, t)?;
                self.ext2(extops::STIND, dst, src, 0, st as u32);
            }
            (Cls::Scalar(src), Cls::Scalar(dst)) => self.scalar_bit_cast(src, dst)?,
        }
        Ok(true)
    }

    fn scalar_bit_cast(&mut self, src: Store, dst: Store) -> Result<()> {
        use crate::extops::conv;
        if src == dst {
            return Ok(());
        }
        let normalized = |s| match s {
            Store::NInt => Ok(Kind::I8),
            _ => kind_of_store(s).ok_or("invalid scalar bitcast"),
        };
        let (source, kind) = (normalized(src)?, normalized(dst)?);
        if src == Store::NInt {
            self.convert(conv::I8, Kind::I8)?;
        }
        if source == kind {
            return if dst == Store::NInt { self.convert(conv::I, Kind::NI) } else { Ok(()) };
        }
        let op = source.tag().zip(kind.tag())
            .and_then(|(from, to)| super::promote::bitcast_op(from, to))
            .ok_or("invalid scalar bitcast")?;
        let (e, v) = self.pop()?;
        let out = self.push_slot(kind)?;
        self.ext2(extops::ARITH, out, v, 0, extops::with_kinds(op as u32, e.kind.tag(), None));
        if dst == Store::NInt {
            self.convert(conv::I, Kind::NI)?;
        }
        Ok(())
    }
}
