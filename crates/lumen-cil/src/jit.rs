//! CIL under the shared JIT of `lumen-vm` (`Lang::JIT` and the extension-op lowering).
//!
//! Values: `float64` is the number tag and `int64` the integer tag, so locals of those types
//! live unboxed in machine registers; `int32` is the `Lang::JIT_I32` tag, so its arithmetic,
//! bit operations, shifts, compares and branches run inline on the registers' slots. Object
//! references (and method values) are `Gc` handles counted inline. Calls of translated methods
//! are direct: [`resolve_direct`] finds a method value's closure.
//!
//! Extension ops ([`lower`]):
//!
//! - `int32` operations (the `ARITH` and `CMP` forms an `int32` pair can take) are `ExtJit::I32`.
//! - [`scalar`] gives the other arithmetic, comparisons, conversions and one-argument math
//!   functions inline forms, by the operand kinds the translator noted.
//! - [`memory`] gives field, element, length and pointer accesses, and copies of small structs
//!   without references, the CoreCLR offsets to access inline after the null, bounds and type
//!   checks.
//! - What an inline form declines runs [`fast_leaf`] (`ext_fast`), then the full helper, which
//!   throws.
//! - Frame blocks and struct returns are `ExtJit::State`.
//! - Cached virtual targets run the leaf. Statics that no longer change are constants
//!   (`Runtime::fixed_static`); other initialized ones are read in place or by the leaf.
//! - Class initialization, cache misses, allocation, type tests, boxing and delegates run
//!   through the full helper.
//! - Small normal `endfinally` switches use an I4 guard and native branches.
//!   Exception dispatch, large switches, async suspension and debugger traps leave native code.

use lumen_vm::bytecode::jit::{CallSpec, EqSpec, ExtJit, ExtLeaf, I32Op, IntDivSpec, IntRound, JitSpec, RcSpec, Truth};
use lumen_vm::bytecode::{ArithOp, Callee, Closure, Insn, Lang, Proto};
use lumen_vm::heap::GcBox;

use crate::extops::{self, conv, AOp, Cond};
use crate::generics::{GLDSFLD, GLOOKUP, GSTSFLD, GVMTARGET};
use crate::heap::Obj;
use crate::runtime::Runtime;
use crate::value::{Value, T_BOOL, T_CELL, T_FUNC, T_I4, T_I8, T_NINT, T_NULL, T_OBJ, T_PTR, T_R4, T_R8, T_STR};

use crate::translate::facts::scalar_tag;
pub use crate::translate::facts::{aggressive, memory, param_guards, plain, prepare, reads};
#[cfg(feature = "llvm")]
pub(crate) use crate::translate::facts::llvm_guards;

/// The static field of `LDSFLD` and `STSFLD`, once its type is initialized: the statics of a type
/// are a table that never grows. A field whose address was taken lives in a cell.
pub fn slot(rt: &Runtime, i: &Insn) -> Option<lumen_vm::bytecode::jit::FixedSlot> {
    if !matches!(i.opcode(), extops::LDSFLD | extops::STSFLD) {
        return None;
    }
    let field = rt.ts.field(crate::types::FieldId(i.aux));
    let ty = rt.ts.ty(field.owner);
    if !matches!(ty.init.get(), crate::types::InitState::Done) {
        return None;
    }
    let addr = std::ptr::from_ref(ty.statics.borrow().get(field.slot as usize)?) as usize;
    let tag = scalar_tag(&field.ty);
    Some(lumen_vm::bytecode::jit::FixedSlot { addr, store: i.opcode() == extops::STSFLD, tag, moved: T_CELL })
}

/// `Lang::JIT` of CIL.
pub const SPEC: JitSpec = JitSpec {
    num_tag: T_R8,
    nil_tag: T_NULL,
    // Null, the numbers, pointers and the reserved boolean: `Lang::trivial`.
    trivial: (1 << (T_BOOL + 1)) - 1,
    truth: &[
        Truth::False,
        // `int32`: tested inline as `Lang::JIT_I32`.
        Truth::Slow,
        Truth::Nonzero,
        Truth::True,
        Truth::True,
        Truth::Slow,
        Truth::Slow,
        Truth::Bool,
        Truth::True,
        Truth::True,
        Truth::True,
        Truth::True,
    ],
    ieee: &[ArithOp::Add, ArithOp::Sub, ArithOp::Mul, ArithOp::Div],
    // Strings (`StrCore`) and objects (`Gc`) both count in a saturating `u32` at the same offset
    // of the allocation their handle points to.
    rc: Some(RcSpec {
        tags: 1 << T_STR | 1 << T_OBJ | 1 << T_FUNC | 1 << T_CELL,
        offset: GcBox::<Obj>::STRONG_OFFSET as i32,
        wide: false,
        sticky: true,
    }),
    // A cell keeps its value behind the object's data pointer, not at an offset of the handle.
    cell: None,
    // Method values keep their closure behind the data pointer too: `JIT_RESOLVE` finds it.
    call: Some(CallSpec { tag: T_FUNC, kind: None, closure: || 0 }),
    int_tag: Some(T_I8),
    num_ints: false,
    int_div: Some(IntDivSpec { div: ArithOp::Div, round: IntRound::Trunc, checked_rem: true }),
    float_mod: None,
    vector: None,
};

const _: () = assert!(GcBox::<Obj>::STRONG_OFFSET == lumen_vm::string::STRONG_OFFSET);

/// `Lang::JIT_EQ` of CIL: references compare by identity, every null equals every null.
pub const EQ: EqSpec = EqSpec { identity: 1 << T_OBJ | 1 << T_FUNC, unit: 1 << T_NULL, distinct: 0 };

/// `Lang::JIT_RESOLVE`: the closure native code calls directly for the value at `v` (as
/// `Lang::callee` finds it), or null (a native, or a method not translated yet).
///
/// # Safety
/// `v` addresses a live value.
pub unsafe extern "C" fn resolve_direct(v: *const u8) -> *const u8 {
    match Runtime::callee(&*(v as *const Value)) {
        Callee::Closure(c) => c as *const Closure<Runtime> as *const u8,
        _ => std::ptr::null(),
    }
}

/// The `ExtLeaf` of the ops `ext_fast` runs, and of a
/// `GLOOKUP` a code variant folded: 0 when it did the op, 1 to leave it to the helper (nothing
/// changed).
///
/// # Safety
/// As `ExtLeaf`: `lang` is the runtime, `proto` the running `Proto<Runtime>`, `regs` its frame's register 0.
pub unsafe extern "C" fn fast_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let p = &*(proto as *const Proto<Runtime>);
    let word = |k: usize| p.code.get(pc as usize + k).copied().unwrap_or(0);
    let i = Insn { word: word(0), aux: word(1), aux2: word(2), len: 2 };
    let regs = regs as *mut Value;
    if i.opcode() == GLOOKUP {
        // A code variant holds the resolved value in place of the lookup index.
        return match p.consts.get(i.aux as usize) {
            Some(Value::Ptr(_)) | None => 1,
            Some(k) => {
                *regs.add(i.a()) = k.clone();
                0
            }
        };
    }
    if (*(lang as *const Runtime)).ext_fast_for(&i, regs, p.consts.as_ptr()) {
        0
    } else {
        1
    }
}

/// Scalar leaf alternatives. Keep checked conversions on the throwing helper.
pub(crate) fn scalar(i: &Insn) -> Option<lumen_vm::bytecode::jit::ScalarOp> {
    use lumen_vm::bytecode::jit::{F32Op, IntOperand, IntWidth, ScalarOp};
    use lumen_vm::bytecode::CmpOp;

    let int = |tag: u8| {
        let width = match tag {
            T_I4 => IntWidth::I32,
            T_I8 | T_NINT => IntWidth::I64,
            T_PTR => IntWidth::Pointer,
            _ => return None,
        };
        // An integer cast to a pointer is one in name only.
        let integer = (tag == T_PTR).then_some(T_NINT);
        Some(IntOperand { tag, integer, width })
    };
    let wide = |x: u8, y: u8| match (x, y) {
        (T_I8, T_I8) => Some(T_I8),
        (T_NINT, T_NINT | T_I4) | (T_I4, T_NINT) => Some(T_NINT),
        _ => None,
    };
    match i.opcode() {
        extops::ARITH => {
            let op = AOp::from_u32(i.aux)?;
            let (x, y) = extops::kinds(i.aux);
            if matches!(op, AOp::ToBits | AOp::FromBits) {
                use lumen_vm::bytecode::op::RegType;
                let from = match (op, x?) {
                    (AOp::ToBits, T_R4) => RegType::F32,
                    (AOp::ToBits, T_R8) => RegType::F64,
                    (AOp::FromBits, T_I4) => RegType::I32,
                    (AOp::FromBits, T_I8) => RegType::I64,
                    _ => return None,
                };
                return Some(ScalarOp::Bitcast { from });
            }
            if op == AOp::IsNaN && matches!(x, Some(T_R4 | T_R8)) {
                return Some(ScalarOp::IsNaN { double: x == Some(T_R8) });
            }
            if op == AOp::Neg {
                use lumen_vm::bytecode::op::RegType;
                let ty = match x? {
                    T_I4 => RegType::I32,
                    T_I8 => RegType::I64,
                    T_R4 => RegType::F32,
                    T_R8 => RegType::F64,
                    _ => return None,
                };
                return Some(ScalarOp::Neg { ty });
            }
            if x == Some(T_R8) && (y == Some(T_R8) || op.is_unary()) {
                use lumen_vm::bytecode::F64Op;
                let op = match op {
                    AOp::Abs => F64Op::Abs,
                    AOp::Min => F64Op::Min,
                    AOp::Max => F64Op::Max,
                    AOp::Math => match crate::arith::MATH.get(extops::math_fn(i.aux))?.name {
                        "Sqrt" => F64Op::Sqrt,
                        "Floor" => F64Op::Floor,
                        "Ceiling" => F64Op::Ceil,
                        _ => return None,
                    },
                    _ => return None,
                };
                return Some(ScalarOp::F64 { op });
            }
            if (x, y) == (Some(T_R4), Some(T_R4)) || (x == Some(T_R4) && matches!(op, AOp::Abs | AOp::Math)) {
                let op = match op {
                    AOp::Abs => F32Op::Abs,
                    AOp::Math => {
                        let f = crate::arith::MATH.get(extops::math_fn(i.aux))?;
                        match f.name {
                            "Sqrt" => F32Op::Sqrt,
                            "Floor" => F32Op::Floor,
                            "Ceiling" => F32Op::Ceil,
                            _ => F32Op::Call(f.bits),
                        }
                    }
                    AOp::Min => F32Op::Min,
                    AOp::Max => F32Op::Max,
                    _ => return None,
                };
                return Some(ScalarOp::F32 { op });
            }
            let (x, y) = (int(x?)?, int(y?)?);
            let (p, q) = (x.tag == T_PTR, y.tag == T_PTR);
            // An address moved by a distance is an address; all else is as wide as its operands.
            let to = match op {
                // Shift counts are reduced modulo the width of the left
                // operand. An int32 count must not narrow a 64-bit value.
                AOp::Shl | AOp::Shr | AOp::ShrUn if !p && matches!(y.tag, T_I4 | T_NINT) => x.tag,
                AOp::Add if p != q => T_PTR,
                AOp::Sub if p && !q => T_PTR,
                AOp::Sub if p == q => if p { T_NINT } else { wide(x.tag, y.tag)? },
                AOp::And | AOp::Or | AOp::Xor if p && !q => T_NINT,
                AOp::Add | AOp::Mul | AOp::And | AOp::Or | AOp::Xor if !p && !q => wide(x.tag, y.tag)?,
                _ => return None,
            };
            Some(ScalarOp::Int { op: i32_arith(op)?, x, y, to: int(to)? })
        }
        extops::CONV => {
            let (source, flags) = (extops::kinds(i.aux).0, i.aux & 0xffff);
            if let Some(from) = source.and_then(int) {
                // `conv.u` of an int32 extends the 32-bit pattern with zeros.
                let zero = matches!(flags & 0xff, conv::U8 | conv::U) || flags & conv::UN != 0;
                let from = IntOperand { width: if from.tag == T_I4 && zero { IntWidth::U32 } else { from.width }, ..from };
                let to = |tag, width| Some(ScalarOp::IntConvert { from, to: IntOperand { tag, integer: None, width } });
                return match flags & !conv::UN {
                    conv::I1 => to(T_I4, IntWidth::I8),
                    conv::U1 => to(T_I4, IntWidth::U8),
                    conv::I2 => to(T_I4, IntWidth::I16),
                    conv::U2 => to(T_I4, IntWidth::U16),
                    conv::I4 | conv::U4 => to(T_I4, IntWidth::I32),
                    conv::I8 | conv::U8 => to(T_I8, IntWidth::I64),
                    conv::I | conv::U => to(T_NINT, IntWidth::I64),
                    conv::R4 if from.tag == T_I4 => Some(ScalarOp::I32ToF32 { unsigned: zero }),
                    _ => None,
                };
            }
            match flags {
                conv::R4 if source == Some(T_R4) => Some(ScalarOp::F32 { op: F32Op::Copy }),
                conv::R4 if source == Some(T_R8) => Some(ScalarOp::FloatConvert { to_double: false }),
                // A stack join has no static input hint. The selected edge
                // may already carry a double, which must keep its exact bits.
                conv::R8 if source == Some(T_R4) || (source.is_none() && i.a() == i.b()) => {
                    Some(ScalarOp::FloatConvert { to_double: true })
                }
                conv::I4 | conv::U4 if source == Some(T_R4) => Some(ScalarOp::F32ToI32 { unsigned: flags == conv::U4 }),
                _ => None,
            }
        }
        extops::CMP => {
            let cond = Cond::from_u32(i.aux)?;
            let (x, y) = extops::kinds(i.aux);
            if let (Some(x), Some(y)) = (x.and_then(int), y.and_then(int)) {
                let op = match (x.tag, y.tag) {
                    (T_PTR, T_I4) | (T_I4, T_PTR) => return None,
                    // Addresses have no sign.
                    (T_PTR, _) | (_, T_PTR) => i32_cmp(match cond {
                        Cond::Lt => Cond::LtUn,
                        Cond::Le => Cond::LeUn,
                        Cond::Gt => Cond::GtUn,
                        Cond::Ge => Cond::GeUn,
                        c => c,
                    }),
                    _ => i32_cmp(cond),
                };
                return Some(ScalarOp::IntCompare { op, x, y });
            }
            let double = match (x, y, cond) {
                // `GtUn` with null is how a reference is tested for not being null.
                (None, None, Cond::Eq | Cond::Ne | Cond::GtUn) => {
                    let tags = 1 << T_OBJ | 1 << T_STR | 1 << T_FUNC | 1 << T_CELL;
                    return Some(ScalarOp::HandleCompare { op: i32_cmp(cond), tags, nil: T_NULL });
                }
                (Some(T_R4), Some(T_R4), _) => false,
                (Some(T_R8), Some(T_R8), _) => true,
                _ => return None,
            };
            // Unordered relations pass on NaN, so negate the opposite ordered predicate.
            let (op, negate) = match cond {
                Cond::Eq => (CmpOp::Eq, false),
                Cond::Ne => (CmpOp::Ne, false),
                Cond::Lt => (CmpOp::Lt, false),
                Cond::Le => (CmpOp::Le, false),
                Cond::Gt => (CmpOp::Gt, false),
                Cond::Ge => (CmpOp::Ge, false),
                Cond::LtUn => (CmpOp::Ge, true),
                Cond::LeUn => (CmpOp::Gt, true),
                Cond::GtUn => (CmpOp::Le, true),
                Cond::GeUn => (CmpOp::Lt, true),
            };
            Some(if double { ScalarOp::F64Compare { op, negate } } else { ScalarOp::F32Compare { op, negate } })
        }
        _ => None,
    }
}

fn i32_arith(op: AOp) -> Option<I32Op> {
    Some(match op {
        AOp::Add => I32Op::Add,
        AOp::Sub => I32Op::Sub,
        AOp::Mul => I32Op::Mul,
        AOp::Div => I32Op::Div,
        AOp::DivUn => I32Op::DivUn,
        AOp::Rem => I32Op::Rem,
        AOp::RemUn => I32Op::RemUn,
        AOp::And => I32Op::And,
        AOp::Or => I32Op::Or,
        AOp::Xor => I32Op::Xor,
        AOp::Shl => I32Op::Shl,
        AOp::Shr => I32Op::Shr,
        AOp::ShrUn => I32Op::ShrUn,
        _ => return None,
    })
}

fn i32_cmp(c: Cond) -> I32Op {
    match c {
        Cond::Eq => I32Op::Eq,
        Cond::Ne => I32Op::Ne,
        Cond::Lt => I32Op::Lt,
        Cond::LtUn => I32Op::LtUn,
        Cond::Le => I32Op::Le,
        Cond::LeUn => I32Op::LeUn,
        Cond::Gt => I32Op::Gt,
        Cond::GtUn => I32Op::GtUn,
        Cond::Ge => I32Op::Ge,
        Cond::GeUn => I32Op::GeUn,
    }
}

/// `Lang::jit_ext`: how native code runs extension op `i` (see the module docs). Every write
/// of an op is in its `writes`; an op whose writes depend on its operands leaves native code.
pub fn lower(i: &Insn) -> ExtJit {
    let (a, b, c) = (i.a() as u8, i.b() as u8, i.c() as u8);
    let one = Some((a, 1));
    let call = ExtJit::Call { writes: one, branch: None };
    let effect = ExtJit::Call { writes: None, branch: None };
    let leaf = ExtJit::Leaf { writes: one, leaf: fast_leaf };
    let store = ExtJit::Leaf { writes: None, leaf: fast_leaf };
    let int32 = |op: I32Op| ExtJit::I32 { op, dst: a, x: b, y: c, leaf: Some(fast_leaf as ExtLeaf) };
    let both32 = extops::kinds(i.aux) == (Some(T_I4), Some(T_I4));
    match i.opcode() {
        extops::ARITH => match AOp::from_u32(i.aux) {
            Some(op) => match i32_arith(op) {
                Some(op) if both32 => int32(op),
                _ => leaf,
            },
            None => call,
        },
        extops::CMP => match Cond::from_u32(i.aux) {
            Some(cond) if both32 => int32(i32_cmp(cond)),
            Some(_) => leaf,
            None => call,
        },
        extops::CONV if i.aux & 0xffff == conv::R8 => ExtJit::ToNum { dst: a, src: b },
        extops::CONV => leaf,
        GLDSFLD => call,
        GVMTARGET if b == a.wrapping_add(1) => ExtJit::Call { writes: Some((a, 2)), branch: None },
        GLOOKUP | extops::LDSTR | extops::LDSFLD => leaf,
        extops::STSFLD => store,
        GSTSFLD => effect,
        extops::NEWOBJ | extops::CASTCLASS | extops::ISINST | extops::NEWARR | extops::BOX | extops::UNBOX | extops::NEWMDARR => call,
        extops::LDFLD | extops::LDELEM | extops::LDLEN | extops::ISTYPE => leaf,
        extops::ENDFINALLY if c != 0 => ExtJit::Pass { reg: a, tags: 1 << T_I4, writes: None },
        extops::NULLCHK => ExtJit::Pass { reg: a, tags: 1 << T_OBJ | 1 << T_STR | 1 << T_FUNC | 1 << T_CELL, writes: None },
        extops::STFLD | extops::STELEM => store,
        // `LDVIRT` rewrites the receiver in `R(A+1)` for a value-type target.
        extops::LDVIRT if b == a.wrapping_add(1) => ExtJit::Leaf { writes: Some((a, 2)), leaf: fast_leaf },
        extops::MDELEM if i.aux & extops::MD_ADDR == 0 && i.aux & extops::MD_SET != 0 => effect,
        extops::MDELEM => call,
        extops::COPY | extops::ZERO | extops::TAKE if c != 0 && i.aux & (extops::BLOCK | extops::ELEMS) == 0 => store,
        extops::FRAME if i.aux & extops::FRAME_HEAP == 0 => ExtJit::State { writes: one },
        extops::RETV => ExtJit::State { writes: one },
        extops::FRAME_END => ExtJit::State { writes: None },
        extops::TAIL_PINS | extops::ARRAY_REF | extops::INITARR | extops::COPY | extops::ZERO | extops::TAKE | extops::XFER => effect,
        extops::FNPTR if c != 0 && c == a.wrapping_add(1) => ExtJit::Call { writes: Some((a, 2)), branch: None },
        extops::UNBOXV if c != 0 => effect,
        extops::FRAME | extops::BOXV | extops::UNBOXV | extops::LDSFLDA | extops::LOCALLOC | extops::FNPTR | extops::PIN => call,
        extops::LEA | extops::LDIND | extops::ADDR | extops::LDELEMA => leaf,
        extops::STIND => store,
        extops::MKREFANY => effect,
        extops::REFANYVAL | extops::REFANYTYPE => call,
        extops::LDFTN | extops::LDVIRTFTN | extops::NEWDELEGATE | extops::ADOPT => call,
        _ => ExtJit::Deopt,
    }
}

#[cfg(feature = "llvm")]
/// An application can itself ship libraries named System.* or Microsoft.*.
/// Use the actual framework directory when available. This controls only
/// eager LLVM compilation, never resolution of CoreLib calls.
pub(crate) fn llvm_application(rt: &Runtime, asm: crate::metadata::AsmId) -> bool {
    if !rt.ts.is_framework(asm) {
        return true;
    }
    let universe = &rt.ts.universe;
    let Some(dir) = universe.get(asm).path.as_deref().and_then(|p| p.parent()) else { return false };
    universe.assemblies().iter().find(|a| a.name == "System.Private.CoreLib")
        .and_then(|a| a.path.as_deref()?.parent()).is_some_and(|framework| framework != dir)
}
