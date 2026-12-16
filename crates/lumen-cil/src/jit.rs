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
//! - Exception regions, `endfinally`, async suspension and the debugger's trap leave native code.

use lumen_vm::bytecode::jit::{CallSpec, EqSpec, ExtJit, ExtLeaf, I32Op, IntDivSpec, IntRound, JitSpec, RcSpec, Truth};
use lumen_vm::bytecode::{ArithOp, Callee, Closure, Insn, Lang, Proto};
use lumen_vm::heap::GcBox;

use crate::extops::{self, conv, AOp, Cond};
use crate::generics::{GLDSFLD, GLOOKUP, GSTSFLD, GVMTARGET};
use crate::heap::Obj;
use crate::metadata::{MethodSignature, SigType};
use crate::runtime::Runtime;
use crate::types::MethodId;
use crate::value::{Value, T_BOOL, T_CELL, T_FUNC, T_I4, T_I8, T_NINT, T_NULL, T_OBJ, T_PTR, T_R4, T_R8, T_STR};

/// How a trivial value of storage kind `st` is laid out, with the tag of its stack value.
pub(crate) fn scalar_width(st: crate::types::Store) -> Option<(u8, lumen_vm::bytecode::jit::MemWidth)> {
    use crate::types::Store;
    use lumen_vm::bytecode::jit::MemWidth;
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
pub fn memory(i: &Insn) -> Option<lumen_vm::bytecode::jit::MemoryOp> {
    use crate::heap::{EXTERNAL, REF_BIAS, SYNC_OFFSET};
    use crate::types::Store;
    use crate::value::{T_I4, T_NINT, T_PTR};
    use lumen_vm::bytecode::jit::{ArrayLayout, ElementOp, MemoryBase, MemoryOp, MemWidth};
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

/// The tag of the values of a primitive type.
fn scalar_tag(t: &SigType) -> Option<u8> {
    Some(match t {
        SigType::Bool | SigType::Char | SigType::I1 | SigType::U1 | SigType::I2 | SigType::U2 | SigType::I4 | SigType::U4 => T_I4,
        SigType::I8 | SigType::U8 => T_I8,
        SigType::R4 => T_R4,
        SigType::R8 => T_R8,
        _ => return None,
    })
}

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
        GLDSFLD | GVMTARGET => call,
        GLOOKUP | extops::LDSFLD => leaf,
        extops::STSFLD => store,
        GSTSFLD => effect,
        extops::NEWOBJ | extops::CASTCLASS | extops::ISINST | extops::NEWARR | extops::BOX | extops::UNBOX | extops::NEWMDARR => call,
        extops::LDFLD | extops::LDELEM | extops::LDLEN | extops::ISTYPE => leaf,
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
        extops::INITARR | extops::COPY | extops::ZERO | extops::TAKE | extops::XFER => effect,
        extops::FRAME | extops::BOXV | extops::UNBOXV | extops::LDSFLDA | extops::LOCALLOC | extops::FNPTR => call,
        extops::LEA | extops::LDIND | extops::ADDR | extops::LDELEMA => leaf,
        extops::STIND => store,
        extops::MKREFANY => effect,
        extops::REFANYVAL | extops::REFANYTYPE => call,
        extops::LDFTN | extops::LDVIRTFTN | extops::NEWDELEGATE | extops::ADOPT => call,
        _ => ExtJit::Deopt,
    }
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
        extops::LDIND if i.aux & atomic == 0 => one(b),
        extops::STFLD | extops::STIND | extops::TAKE | extops::MKREFANY => two(a, b),
        extops::COPY if i.aux & (extops::BLOCK | extops::ELEMS) == 0 => two(a, b),
        extops::ZERO if i.aux & extops::BLOCK == 0 => one(a),
        extops::STELEM if c == b.wrapping_add(1) => [(a, 1), (b, 2)],
        extops::NULLCHK | extops::STSFLD | extops::INITARR | extops::FRAME_END | GSTSFLD => one(a),
        extops::XFER => [(a, b), (a, 0)],
        extops::LDSFLD | extops::NEWOBJ | extops::FRAME | extops::LDSFLDA | extops::LDFTN | GLOOKUP | GLDSFLD => none,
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

/// LLVM can also remove repeated tag checks on 32-bit operands from the
/// guarded entry. The direct scalar ABI uses the same declared types.
pub(crate) fn llvm_guards(sig: &MethodSignature) -> Vec<u64> {
    sig.has_this.then_some(0u64).into_iter()
        .chain(sig.params.iter().map(|ty| scalar_tag(ty).map_or(0, |tag| 1u64 << tag)))
        .collect()
}

/// Whether a method asks to skip tiering (`MethodImplOptions.AggressiveOptimization`): its
/// prototype then gets native code at its first entry (`Proto::request_native`).
pub fn aggressive(impl_flags: u16) -> bool {
    impl_flags & 0x0200 != 0
}

/// An application can itself ship libraries named System.* or Microsoft.*.
/// Use the actual framework directory when available. This controls only
/// eager LLVM compilation, never resolution of CoreLib calls.
fn llvm_application(rt: &Runtime, asm: crate::metadata::AsmId) -> bool {
    if !rt.ts.is_framework(asm) {
        return true;
    }
    let universe = &rt.ts.universe;
    let Some(dir) = universe.get(asm).path.as_deref().and_then(|p| p.parent()) else { return false };
    universe.assemblies().iter().find(|a| a.name == "System.Private.CoreLib")
        .and_then(|a| a.path.as_deref()?.parent()).is_some_and(|framework| framework != dir)
}

/// What the translated prototype of `method` tells the JIT beyond its code: the parameter
/// guards its declared types give, and native code at the first entry for an
/// `AggressiveOptimization` method. Async bodies keep the defaults.
pub fn prepare(rt: &Runtime, method: MethodId, p: &Proto<Runtime>) {
    if p.vararg || crate::async_rt::is_async(rt, method) {
        return;
    }
    let md = rt.ts.method(method);
    let guards = if lumen_vm::bytecode::jit::llvm::enabled() {
        llvm_guards(md.sig())
    } else {
        param_guards(md.sig())
    };
    p.set_param_guards(guards);
    if aggressive(md.impl_flags)
        || (lumen_vm::bytecode::jit::llvm::on_demand() && llvm_application(rt, md.asm))
    {
        p.request_native();
    }
}
