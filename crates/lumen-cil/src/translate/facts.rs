//! Exact storage and operand facts used during IL translation. Bytecode
//! promotion and native lowering must agree on layout, tags and liveness.

use lumen_vm::bytecode::{ArithOp, Insn, Proto};

use crate::extops::{self, AOp};
use crate::generics::{GLDSFLD, GLOOKUP, GSTSFLD, GVMTARGET};
use crate::metadata::{MethodSignature, SigType};
use crate::types::MethodId;
use crate::runtime::Runtime;
use crate::value::{T_I4, T_I8, T_NINT, T_OBJ, T_PTR, T_R4, T_R8};

/// How a trivial value of storage kind `st` is laid out, with the tag of its stack value.
pub(crate) fn scalar_width(st: crate::types::Store) -> Option<(u8, lumen_vm::bytecode::MemWidth)> {
    use crate::types::Store;
    use lumen_vm::bytecode::MemWidth;
    Some(match st {
        Store::I1 => (T_I4, MemWidth::I8),
        Store::U1 => (T_I4, MemWidth::U8),
        Store::I2 => (T_I4, MemWidth::I16),
        Store::U2 => (T_I4, MemWidth::U16),
        Store::I4 => (T_I4, MemWidth::Word),
        Store::I8 => (T_I8, MemWidth::Wide),
        Store::NInt => (T_NINT, MemWidth::Wide),
        Store::Ptr => (T_PTR, MemWidth::Pointer),
        Store::R4 => (T_R4, MemWidth::Word),
        Store::R8 => (T_R8, MemWidth::Wide),
        Store::Ref | Store::Struct => return None,
    })
}

/// Describe operations with an exact scalar representation. The ordinary
/// extension handles conversions, atomic operations, external bodies and GC.
pub fn memory(i: &Insn) -> Option<lumen_vm::bytecode::MemoryOp> {
    use crate::heap::{EXTERNAL, REF_BIAS, SYNC_OFFSET};
    use crate::types::Store;
    use lumen_vm::bytecode::{ArrayLayout, ElementOp, MemoryBase, MemoryOp, MemWidth};
    let pointer = |reg: usize| MemoryBase { reg: reg as u8, tag: T_PTR, integer: Some(T_NINT), offset: 0, header: None };
    let (a, b) = (i.a(), i.b());
    let bias = REF_BIAS as i32;
    let array = |reg: usize| MemoryBase { reg: reg as u8, tag: T_OBJ, integer: None, offset: 0, header: Some((bias, SYNC_OFFSET as i32, 0)) };
    let layout = ArrayLayout {
        len: bias + 8,
        data: bias + 16,
        outside: (SYNC_OFFSET as i32, EXTERNAL),
        size: (bias, std::mem::offset_of!(crate::types::MethodTable, flags) as i32),
    };
    let element = |arr: usize, index: usize, op| Some(MemoryOp::Element { array: array(arr), index: (index as u8, T_I4), layout, op });
    match i.opcode() {
        extops::LDLEN => {
            let base = MemoryBase { offset: layout.len, ..array(b) };
            return Some(MemoryOp::Load { base, dst: a as u8, tag: T_NINT, width: MemWidth::Length });
        }
        extops::ISTYPE => {
            let id = std::mem::offset_of!(crate::types::MethodTable, type_id) as i32;
            return Some(MemoryOp::Is { base: array(b), through: (bias, id), word: i.aux, dst: a as u8, tag: T_I4 });
        }
        extops::LDELEMA => return element(b, i.c(), ElementOp::Address { dst: a as u8, tag: T_PTR }),
        extops::LDELEM => {
            let st = Store::from_u8(i.aux as u8);
            if st == Store::Ref {
                return element(b, i.c(), ElementOp::LoadHandle { dst: a as u8, tag: T_OBJ, bias });
            }
            let (tag, width) = scalar_width(st)?;
            return element(b, i.c(), ElementOp::Load { dst: a as u8, tag, width });
        }
        extops::STELEM => {
            let (tag, width) = scalar_width(Store::from_u8(i.aux as u8))?;
            return element(a, b, ElementOp::Store { src: i.c() as u8, tag, width });
        }
        _ => {}
    }
    let store = matches!(i.opcode(), extops::STIND | extops::STFLD);
    let reg = if store { a } else { b };
    let (base, st) = match i.opcode() {
        extops::COPY | extops::TAKE | extops::ZERO
            if (1..=128).contains(&i.c()) && i.c().is_multiple_of(4) && i.aux & (extops::BLOCK | extops::ELEMS) == 0 =>
        {
            return Some(MemoryOp::Copy {
                dst: pointer(a),
                src: (i.opcode() != extops::ZERO).then(|| pointer(b)),
                bytes: i.c() as u8,
            });
        }
        extops::LEA => {
            let base = MemoryBase { offset: i.aux.try_into().ok()?, integer: None, ..pointer(b) };
            return Some(MemoryOp::Address { base, dst: a as u8, tag: T_PTR, body: None });
        }
        extops::LDIND | extops::STIND
            if i.aux & (extops::ATOMIC_XCHG | extops::ATOMIC_ADD | extops::ATOMIC_CAS) == 0 =>
        {
            (pointer(reg), Store::from_u8(i.aux as u8))
        }
        extops::LDFLD | extops::STFLD | extops::ADDR => {
            let (off, st, from_ptr) = crate::objects::field_parts(i.aux);
            let base = if from_ptr {
                MemoryBase { offset: off as i32, ..pointer(reg) }
            } else {
                MemoryBase {
                    reg: reg as u8,
                    tag: T_OBJ,
                    integer: None,
                    offset: (REF_BIAS + off) as i32,
                    header: Some((REF_BIAS as i32, SYNC_OFFSET as i32, EXTERNAL)),
                }
            };
            if i.opcode() == extops::ADDR {
                let body = (!from_ptr).then_some((std::mem::offset_of!(crate::types::MethodTable, data_off) as i32, REF_BIAS as i32));
                return Some(MemoryOp::Address { base, dst: a as u8, tag: T_PTR, body });
            }
            (base, st)
        }
        _ => return None,
    };
    if st == Store::Ref && !store {
        return Some(MemoryOp::LoadHandle { base, dst: a as u8, tag: T_OBJ, bias });
    }
    let (tag, width) = scalar_width(st)?;
    Some(if store {
        MemoryOp::Store { base, src: b as u8, tag, width }
    } else {
        MemoryOp::Load { base, dst: a as u8, tag, width }
    })
}

/// `Lang::jit_plain`.
pub fn plain(rt: &Runtime, i: &Insn) -> bool {
    use crate::types::Store;
    let store = match i.opcode() {
        extops::ARITH | extops::CONV | extops::CMP | extops::LDLEN | extops::ISTYPE => return true,
        extops::LEA | extops::ADDR | extops::LDELEMA => return true,
        extops::FRAME => return i.aux & extops::FRAME_HEAP == 0,
        extops::LDSFLD => return scalar_tag(&rt.ts.field(crate::types::FieldId(i.aux)).ty).is_some(),
        extops::LDELEM | extops::LDIND => Store::from_u8(i.aux as u8),
        extops::LDFLD => crate::objects::field_parts(i.aux).1,
        // `R(A)` of the core's arithmetic and comparisons is a number.
        _ => return i.op().is_some_and(|op| ArithOp::of(op).is_some() || lumen_vm::bytecode::CmpOp::of(op).is_some()),
    };
    !matches!(store, Store::Ref | Store::Struct)
}

/// Full evaluation-stack representation of a scalar signature type.
/// Small integers are widened on the stack, even for narrow field storage.
pub(crate) fn scalar_store(t: &SigType) -> Option<crate::types::Store> {
    use crate::types::Store;
    Some(match t {
        SigType::Bool | SigType::Char | SigType::I1 | SigType::U1 | SigType::I2 | SigType::U2 | SigType::I4 | SigType::U4 => Store::I4,
        SigType::I8 | SigType::U8 => Store::I8,
        SigType::R4 => Store::R4,
        SigType::R8 => Store::R8,
        _ => return None,
    })
}

pub(crate) fn scalar_tag(t: &SigType) -> Option<u8> {
    scalar_width(scalar_store(t)?).map(|(tag, _)| tag)
}

/// `Lang::jit_ext_reads`: the registers extension op `i` reads, where they are known exactly.
pub fn reads(i: &Insn) -> Option<[(u8, u8); 2]> {
    let (a, b, c) = (i.a() as u8, i.b() as u8, i.c() as u8);
    let one = |r: u8| [(r, 1), (r, 0)];
    let two = |x: u8, y: u8| [(x, 1), (y, 1)];
    let none = [(0, 0), (0, 0)];
    let atomic = extops::ATOMIC_XCHG | extops::ATOMIC_ADD | extops::ATOMIC_CAS;
    Some(match i.opcode() {
        extops::CMP | extops::LDELEM | extops::LDELEMA | extops::NEWDELEGATE => two(b, c),
        extops::PIN => two(b, c),
        extops::FNPTR if c != 0 => two(b, c),
        extops::ENDFINALLY | extops::UNBOXV if c != 0 => two(a, b),
        extops::ARITH => match AOp::from_u32(i.aux) {
            Some(op) if op.is_unary() => one(b),
            Some(_) => two(b, c),
            None => return None,
        },
        extops::CONV
        | extops::LDFLD
        | extops::LDLEN
        | extops::LDVIRT
        | extops::CASTCLASS
        | extops::ISINST
        | extops::ISTYPE
        | extops::NEWARR
        | extops::BOX
        | extops::UNBOX
        | extops::LEA
        | extops::ADDR
        | extops::BOXV
        | extops::UNBOXV
        | extops::RETV
        | extops::LOCALLOC
        | extops::FNPTR
        | extops::REFANYVAL
        | extops::REFANYTYPE
        | extops::LDVIRTFTN
        | GVMTARGET => one(b),
        extops::LDIND => match i.aux & atomic {
            0 => one(b),
            extops::ATOMIC_XCHG | extops::ATOMIC_ADD => two(b, c),
            extops::ATOMIC_CAS => [(b, 1), (c, 2)],
            _ => return None,
        },
        extops::MDELEM => {
            let rank = i.aux as u8;
            if !(1..=32).contains(&rank) {
                return None;
            }
            // B is the array. C starts the index range. Only a store
            // also reads A, which may alias an unrelated local. Fall back
            // to all registers when the inputs need three separate ranges.
            if i.aux & extops::MD_SET == 0 {
                [(b, 1), (c, rank)]
            } else if c.checked_add(rank) == Some(a) {
                [(b, 1), (c, rank + 1)]
            } else if b.checked_add(1) == Some(c) {
                [(b, rank + 1), (a, 1)]
            } else {
                return None;
            }
        }
        extops::STFLD | extops::STIND | extops::TAKE | extops::MKREFANY => two(a, b),
        extops::COPY if i.aux & (extops::BLOCK | extops::ELEMS) == 0 => two(a, b),
        extops::ZERO if i.aux & extops::BLOCK == 0 => one(a),
        extops::STELEM if c == b.wrapping_add(1) => [(a, 1), (b, 2)],
        extops::NULLCHK | extops::STSFLD | extops::ARRAY_REF | extops::INITARR | extops::FRAME_END | GSTSFLD => one(a),
        extops::XFER => [(a, b), (a, 0)],
        extops::TAIL_PINS => [(a, 1), (b, c)],
        extops::LDSTR | extops::LDSFLD | extops::NEWOBJ | extops::FRAME | extops::LDSFLDA | extops::LDFTN | GLOOKUP | GLDSFLD => none,
        _ => return None,
    })
}

/// The parameter guards of a method (`Proto::set_param_guards`): `int64` and `float64`
/// parameters, the ones native code keeps unboxed, hold their tags (so a compile before the
/// first call, `jit::compile_now`, types them). Other parameters are not guarded: `int32` and
/// `float32` stay boxed, and references, structs, enums, pointers and generic parameters have
/// no single tag.
pub fn param_guards(sig: &MethodSignature) -> Vec<u64> {
    let this = sig.has_this.then_some(0u64);
    this.into_iter()
        .chain(sig.params.iter().map(|p| match p {
            SigType::I8 | SigType::U8 => 1u64 << T_I8,
            SigType::R8 => 1u64 << T_R8,
            _ => 0,
        }))
        .collect()
}

#[cfg(feature = "llvm")]
/// LLVM can also remove repeated tag checks on 32-bit operands from the
/// guarded entry. The direct scalar ABI uses the same declared types.
pub(crate) fn llvm_guards(sig: &MethodSignature) -> Vec<u64> {
    sig.has_this.then_some(0u64).into_iter()
        .chain(sig.params.iter().map(|ty| scalar_tag(ty).map_or(0, |tag| 1u64 << tag)))
        .collect()
}

/// Whether a method asks to skip tiering (`MethodImplOptions.AggressiveOptimization`): its
/// prototype then requests native code at its first entry (`Proto::request_native`).
pub fn aggressive(impl_flags: u16) -> bool {
    impl_flags & 0x0200 != 0
}

/// What the translated prototype of `method` tells the JIT beyond its code: the parameter
/// guards its declared types give, and native code at the first entry for an
/// `AggressiveOptimization` method. Async bodies keep the defaults.
pub fn prepare(rt: &Runtime, method: MethodId, p: &Proto<Runtime>) {
    if p.vararg || crate::async_rt::is_async(rt, method) {
        return;
    }
    let md = rt.ts.method(method);
    #[cfg(feature = "llvm")]
    let guards = if lumen_vm::bytecode::jit::llvm::enabled() {
        llvm_guards(md.sig())
    } else {
        param_guards(md.sig())
    };
    #[cfg(not(feature = "llvm"))]
    let guards = param_guards(md.sig());
    p.set_param_guards(guards);

    #[cfg(feature = "llvm")]
    let eager = lumen_vm::bytecode::jit::llvm::on_demand() && crate::jit::llvm_application(rt, md.asm);
    #[cfg(not(feature = "llvm"))]
    let eager = false;
    if aggressive(md.impl_flags) || eager {
        p.request_native();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_inputs_include_hidden_indices_and_comparands() {
        let ins = |op: u8, a: u8, b: u8, c: u8, aux| Insn {
            word: u32::from_le_bytes([op, a, b, c]),
            aux,
            aux2: 0,
            len: 2,
        };
        let set = extops::MD_SET | 3;
        assert_eq!(reads(&ins(extops::MDELEM, 8, 8, 9, 3)), Some([(8, 1), (9, 3)]));
        assert_eq!(reads(&ins(extops::MDELEM, 12, 1, 9, set)), Some([(1, 1), (9, 4)]));
        assert_eq!(reads(&ins(extops::MDELEM, 1, 8, 9, set)), Some([(8, 4), (1, 1)]));
        assert_eq!(reads(&ins(extops::MDELEM, 1, 3, 9, set)), None);
        assert_eq!(reads(&ins(extops::LDIND, 0, 0, 4, extops::ATOMIC_CAS)), Some([(0, 1), (4, 2)]));
    }
}
