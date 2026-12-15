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
//! - `int32` operations (`ADD_I4`, `SUB_I4`, `MUL_I4`, the `ARITH` and `CMP` forms an `int32`
//!   pair can take) are `ExtJit::I32`; other operand types run [`fast_leaf`] (`ext_fast`), and
//!   what it declines (overflow, a zero divisor) the full helper, which throws.
//! - `conv.r8` is `ExtJit::ToNum`; the other conversions, checked and unary arithmetic run the
//!   leaf.
//! - Field, element and length reads and writes on objects, arrays and pointers (`LDFLD`,
//!   `STFLD`, `LDELEM`, `STELEM`, `LDLEN`, `NULLCHK`, `LEA`, `LDIND`, `STIND`, `ADDR`,
//!   `LDELEMA`) run the leaf: the bounds, null and type checks of `ext_fast`, then the access at
//!   the CoreCLR offset; anything it declines throws through the helper.
//! - Initialized statics, cached virtual targets and small unmanaged struct copies use
//!   the interpreter's fast path. Class initialization, cache misses and managed copies,
//!   allocation, type tests, boxing and delegates run through the full helper.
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
use crate::value::{Value, T_BOOL, T_CELL, T_FUNC, T_I8, T_NULL, T_OBJ, T_R8, T_STR};

/// Describe operations with an exact scalar representation. The ordinary
/// extension handles conversions, atomic operations, external bodies and GC.
pub fn memory(i: &Insn) -> Option<lumen_vm::bytecode::jit::MemoryOp> {
    use crate::heap::{EXTERNAL, REF_BIAS, SYNC_OFFSET};
    use crate::types::Store;
    use crate::value::{T_I4, T_NINT, T_PTR, T_R4};
    use lumen_vm::bytecode::jit::{MemoryBase, MemoryOp};
    let pointer = |reg: usize| MemoryBase { reg: reg as u8, tag: T_PTR, offset: 0, header: None };
    let (a, b) = (i.a(), i.b());
    let store = matches!(i.opcode(), extops::STIND | extops::STFLD);
    let reg = if store { a } else { b };
    let (base, st) = match i.opcode() {
        extops::COPY | extops::TAKE | extops::ZERO
            if (1..=32).contains(&i.c()) && i.c() % 4 == 0 && i.aux & (extops::BLOCK | extops::ELEMS) == 0 =>
        {
            return Some(MemoryOp::Copy {
                dst: pointer(a),
                src: (i.opcode() != extops::ZERO).then(|| pointer(b)),
                bytes: i.c() as u8,
            });
        }
        extops::LEA => {
            let base = MemoryBase { offset: i.aux.try_into().ok()?, ..pointer(b) };
            return Some(MemoryOp::Address { base, dst: a as u8, tag: T_PTR });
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
                    offset: (REF_BIAS + off) as i32,
                    header: Some((REF_BIAS as i32, SYNC_OFFSET as i32, EXTERNAL)),
                }
            };
            if i.opcode() == extops::ADDR {
                return Some(MemoryOp::Address { base, dst: a as u8, tag: T_PTR });
            }
            (base, st)
        }
        _ => return None,
    };
    let (tag, wide) = match st {
        Store::I4 => (T_I4, false),
        Store::I8 => (T_I8, true),
        Store::NInt => (T_NINT, true),
        Store::R4 => (T_R4, false),
        Store::R8 => (T_R8, true),
        _ => return None,
    };
    Some(if store {
        MemoryOp::Store { base, src: b as u8, tag, wide }
    } else {
        MemoryOp::Load { base, dst: a as u8, tag, wide }
    })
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
    int_div: Some(IntDivSpec { div: ArithOp::Div, round: IntRound::Trunc }),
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
    let Some(i) = p.insn(pc as usize) else { return 1 };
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
    use lumen_vm::bytecode::{jit::ScalarOp, CmpOp};

    match i.opcode() {
        extops::CONV => match i.aux {
            conv::I4 | conv::U4 => Some(ScalarOp::F32ToI32 { unsigned: i.aux == conv::U4 }),
            conv::R4 => Some(ScalarOp::I32ToF32 { unsigned: false }),
            flags if flags == (conv::R4 | conv::UN) => Some(ScalarOp::I32ToF32 { unsigned: true }),
            _ => None,
        },
        extops::CMP => {
            // Unordered relations pass on NaN, so negate the opposite ordered predicate.
            let (op, negate) = match Cond::from_u32(i.aux)? {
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
            Some(ScalarOp::F32Compare { op, negate })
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
    match i.opcode() {
        extops::ADD_I4 => int32(I32Op::Add),
        extops::SUB_I4 => int32(I32Op::Sub),
        extops::MUL_I4 => int32(I32Op::Mul),
        extops::ARITH => match AOp::from_u32(i.aux) {
            Some(op) => match i32_arith(op) {
                Some(op) => int32(op),
                None => leaf,
            },
            None => call,
        },
        extops::CMP => match Cond::from_u32(i.aux) {
            Some(cond) => int32(i32_cmp(cond)),
            None => call,
        },
        extops::CONV if i.aux == conv::R8 => ExtJit::ToNum { dst: a, src: b },
        extops::CONV => leaf,
        GLDSFLD | GVMTARGET => call,
        GLOOKUP | extops::LDSFLD => leaf,
        extops::STSFLD => store,
        GSTSFLD => effect,
        extops::NEWOBJ | extops::CASTCLASS | extops::ISINST | extops::NEWARR | extops::BOX | extops::UNBOX | extops::NEWMDARR => call,
        extops::LDFLD | extops::LDELEM | extops::LDLEN => leaf,
        extops::STFLD | extops::STELEM | extops::NULLCHK => store,
        // `LDVIRT` rewrites the receiver in `R(A+1)` for a value-type target.
        extops::LDVIRT if b == a.wrapping_add(1) => ExtJit::Leaf { writes: Some((a, 2)), leaf: fast_leaf },
        extops::MDELEM if i.aux & extops::MD_ADDR == 0 && i.aux & extops::MD_SET != 0 => effect,
        extops::MDELEM => call,
        extops::COPY | extops::ZERO | extops::TAKE if c != 0 && i.aux & (extops::BLOCK | extops::ELEMS) == 0 => store,
        extops::INITARR | extops::FRAME_END | extops::COPY | extops::ZERO | extops::TAKE | extops::XFER => effect,
        extops::FRAME | extops::BOXV | extops::UNBOXV | extops::RETV | extops::LDSFLDA | extops::LOCALLOC | extops::FNPTR => call,
        extops::LEA | extops::LDIND | extops::ADDR | extops::LDELEMA => leaf,
        extops::STIND => store,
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
        extops::ADD_I4 | extops::SUB_I4 | extops::MUL_I4 | extops::CMP | extops::LDELEM | extops::LDELEMA | extops::NEWDELEGATE => two(b, c),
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
        | extops::LDVIRTFTN
        | GVMTARGET => one(b),
        extops::LDIND if i.aux & atomic == 0 => one(b),
        extops::STFLD | extops::STIND | extops::TAKE => two(a, b),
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

/// Whether a method asks to skip tiering (`MethodImplOptions.AggressiveOptimization`): its
/// prototype then gets native code at its first entry (`Proto::request_native`).
pub fn aggressive(impl_flags: u16) -> bool {
    impl_flags & 0x0200 != 0
}

/// What the translated prototype of `method` tells the JIT beyond its code: the parameter
/// guards its declared types give, and native code at the first entry for an
/// `AggressiveOptimization` method. Async bodies keep the defaults.
pub fn prepare(rt: &Runtime, method: MethodId, p: &Proto<Runtime>) {
    if crate::async_rt::is_async(rt, method) {
        return;
    }
    let md = rt.ts.method(method);
    p.set_param_guards(param_guards(&md.sig));
    if aggressive(md.impl_flags) {
        p.request_native();
    }
}
