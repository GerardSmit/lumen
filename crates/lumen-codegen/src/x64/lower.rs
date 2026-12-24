//! IR → x64 [`MInst`]s over virtual registers.
//!
//! Instruction selection follows RyuJIT's containment (docs/jit-notes/lowering-emit.md):
//! - integer constants that fit an `imm32` become immediates of their user (commutative
//!   operands are swapped to get there); constants needed in a register are rematerialized at
//!   each use, so they never hold a register across a loop;
//! - a compare whose only use is a `brif`/`select`/`trap_if` in the same block is emitted right
//!   before it and feeds `jcc`/`cmov` directly from the flags;
//! - an `iadd` used as a load or store address folds into the address mode, with a shift by up to
//!   three as its scale;
//! - a load used once becomes the memory operand of a compare, a test, arithmetic or a conversion;
//! - an `iand` that is only compared with 0 becomes a `test`, and one with 255 a byte compare;
//! - `uext` is free: I32 values are always kept zero-extended in their 64-bit register. `wrap` is
//!   free too where only the low half of the register is read.

use super::inst::*;
use super::regs::*;
use super::Features;
use crate::cfg::Cfg;
use crate::eval;
use crate::ir::*;
use crate::machinst::*;
use lumen_common::fasthash::FastMap;

pub struct Lowered {
    pub vcode: VCode<MInst>,
    /// Bytes of outgoing argument space (including Win64 home space) any call needs.
    pub outgoing: u32,
    pub has_traps: bool,
}

/// Where an argument lives: a register, or a stack offset from the first stack argument slot
/// (on Win64 that includes the 32 bytes of home space).
#[derive(Clone, Copy)]
pub enum ArgLoc {
    Reg(PReg),
    Stack(i32),
}

/// Assign argument locations, and the size of the stack argument area.
pub fn arg_locs(abi: &Abi, tys: &[Type]) -> (Vec<ArgLoc>, u32) {
    let mut out = Vec::with_capacity(tys.len());
    let (mut ni, mut nf, mut ns) = (0, 0, 0);
    for (i, t) in tys.iter().enumerate() {
        let (regs, n) = if t.is_float() {
            (abi.float_args, &mut nf)
        } else {
            (abi.int_args, &mut ni)
        };
        let idx = if abi.positional { i } else { *n };
        if idx < regs.len() {
            out.push(ArgLoc::Reg(regs[idx]));
            *n += 1;
        } else if abi.positional {
            out.push(ArgLoc::Stack(8 * i as i32));
        } else {
            out.push(ArgLoc::Stack(8 * ns));
            ns += 1;
        }
    }
    let size = if abi.positional {
        abi.shadow.max(8 * tys.len() as u32)
    } else {
        8 * ns as u32
    };
    (out, size)
}

fn ret_reg(t: Type) -> PReg {
    if t.is_float() {
        xmm(0)
    } else {
        RAX
    }
}

fn size_of(t: Type) -> Size {
    if t.bits() == 64 {
        Size::S64
    } else {
        Size::S32
    }
}

fn class_of(t: Type) -> RegClass {
    if t.is_float() || t == Type::V128 {
        RegClass::Float
    } else {
        RegClass::Int
    }
}

fn int_cc(cc: IntCC) -> CC {
    match cc {
        IntCC::Eq => CC::E,
        IntCC::Ne => CC::NE,
        IntCC::Slt => CC::L,
        IntCC::Sle => CC::LE,
        IntCC::Sgt => CC::G,
        IntCC::Sge => CC::GE,
        IntCC::Ult => CC::B,
        IntCC::Ule => CC::BE,
        IntCC::Ugt => CC::A,
        IntCC::Uge => CC::AE,
    }
}

/// A wide constant stays in its register for a use that is at most so many instructions on.
const NEAR: usize = 16;

struct Lower<'a> {
    f: &'a Function,
    abi: &'a Abi,
    own: Abi,
    feat: &'a Features,
    vc: VCode<MInst>,
    vregs: Vec<Option<VReg>>,
    /// `uext` results map to their operand, as do `wrap` results of which only the low half of the
    /// register is read.
    alias: Vec<Value>,
    /// Values that are not computed where they are defined, but by what uses them.
    sunk: Vec<bool>,
    /// Sums of a value and another one shifted left: the two values and the distance.
    scaled: FastMap<Value, (Value, Value, u8)>,
    /// The first instruction of the block that is lowered.
    block_start: usize,
    /// The conditions of the branches on several, by what they are combined in.
    chains: FastMap<Value, Chain>,
    /// See [`number_pairs`].
    pairs: FastMap<Value, (Value, Value)>,
    settled: FastMap<Value, Block>,
    /// The stores that change what is in memory, and the conditions that this leaves in the flags for the
    /// branch right after it.
    changes: FastMap<Inst, Change>,
    flags: FastMap<Value, CC>,
    /// Constants that are in registers in the whole function.
    lasting: Vec<(u64, VReg)>,
    bmap: Vec<usize>,
    outgoing: u32,
    has_traps: bool,
    /// Wide constants in registers of the block being made since its last call: the constant, its
    /// register and the last instruction that took it from there.
    near: Vec<(u64, VReg, usize)>,
}

pub fn lower(f: &Function, cfg: &Cfg, abi: &Abi, feat: &Features) -> Result<Lowered, String> {
    if f.sig
        .params
        .iter()
        .chain(&f.sig.results)
        .chain(
            f.sigs
                .iter()
                .flat_map(|s| s.params.iter().chain(&s.results)),
        )
        .any(|t| *t == Type::V128)
    {
        return Err("x64: vectors are internal values, not C ABI parameters/results".into());
    }
    if f.sig.results.len() > 1 {
        return Err("x64: multiple results are not supported".into());
    }
    if std::iter::once(&f.sig).chain(&f.sigs).any(|s| s.own && s.params.iter().any(|t| !t.is_int())) {
        return Err("x64: a float parameter of generated code's own convention may be in a scratch register".into());
    }
    let nv = f.values.len();
    let mut alias: Vec<Value> = (0..nv as u32).map(Value).collect();
    let mut uses = vec![0u32; nv];
    let mut user: Vec<Option<Inst>> = vec![None; nv];
    let mut inst_block: Vec<Option<Block>> = vec![None; f.insts.len()];
    // The uses as an address, and those that read only the low half of the register.
    let mut addressed = vec![0u32; nv];
    let mut halved = vec![0u32; nv];
    // The depth of the innermost loop with a use.
    let mut depth = vec![0u32; nv];
    // How many instructions of its block before each one a load may not be moved past.
    let mut barriers = vec![0u32; f.insts.len()];
    for &b in &cfg.rpo {
        let mut before = 0;
        for &i in &f.blocks[b.index()].insts {
            inst_block[i.index()] = Some(b);
            barriers[i.index()] = before;
            let data = f.inst(i);
            data.for_each_arg(|a| {
                uses[a.index()] += 1;
                user[a.index()] = Some(i);
                depth[a.index()] = depth[a.index()].max(cfg.loop_depth[b.index()]);
            });
            let narrow = |v: Value| f.value_type(v) == Type::I32;
            match *data {
                InstData::Load { addr, .. } | InstData::Prefetch { addr, .. } => addressed[addr.index()] += 1,
                InstData::Store { addr, value, .. } => {
                    addressed[addr.index()] += 1;
                    halved[value.index()] += u32::from(narrow(value));
                    before += 1;
                }
                InstData::Call { .. } | InstData::CallIndirect { .. } | InstData::Trap { .. } => before += 1,
                InstData::TrapIf { .. } => before += 1,
                InstData::Binary { op: BinaryOp::Sdiv | BinaryOp::Udiv | BinaryOp::Srem | BinaryOp::Urem, .. } => {}
                InstData::IntCmp { args, .. } | InstData::Binary { args, .. } if narrow(args[0]) => {
                    args.iter().for_each(|a| halved[a.index()] += 1);
                }
                InstData::Convert { op: ConvOp::Sext | ConvOp::FromSint, arg, .. } if narrow(arg) => halved[arg.index()] += 1,
                InstData::Brif { cond, .. } | InstData::Select { cond, .. } => halved[cond.index()] += 1,
                _ => {}
            }
            if let InstData::Convert {
                op: ConvOp::Uext,
                arg,
                ..
            } = f.inst(i)
            {
                let r = f.results(i)[0];
                alias[r.index()] = alias[arg.index()];
            }
        }
    }
    let constant = |v: Value| crate::opt::const_of(f, v);
    let fits = |v: Value| constant(v).is_some_and(|c| f.value_type(v) == Type::I32 || i32::try_from(c as i64).is_ok());
    for &b in &cfg.rpo {
        for &i in &f.blocks[b.index()].insts {
            if let InstData::Convert { op: ConvOp::Wrap, arg, .. } = *f.inst(i) {
                let r = f.results(i)[0].index();
                if uses[r] == halved[r] && constant(arg).is_none() {
                    alias[r] = alias[arg.index()];
                }
            }
        }
    }
    let mut sunk = vec![false; nv];
    // An overflow flag consumed by the next instruction that emits code: the arithmetic is
    // emitted at the consumer, which tests OF directly (`add; jo`).
    for &b in &cfg.rpo {
        let insts = &f.blocks[b.index()].insts;
        for (k, &i) in insts.iter().enumerate() {
            if !matches!(f.inst(i), InstData::CheckedBinary { .. }) {
                continue;
            }
            let flag = f.results(i)[1];
            let next = insts[k + 1..].iter().copied().find(|&n| {
                !matches!(
                    f.inst(n),
                    InstData::Iconst { .. } | InstData::F32const { .. } | InstData::F64const { .. }
                )
            });
            if uses[flag.index()] == 1
                && next.is_some_and(|n| matches!(f.inst(n),
                    InstData::Brif { cond, .. } | InstData::TrapIf { cond, .. } if *cond == flag))
            {
                sunk[flag.index()] = true;
            }
        }
    }
    // A sum with a value shifted by up to three is one address, and so needs no shift, when sums are
    // all that the shifted value is for.
    let shifted = |v: Value| match f.values[v.index()].def {
        ValueDef::Result(i, 0) => match *f.inst(i) {
            InstData::Binary { op: BinaryOp::Ishl, args: [x, n] } if f.value_type(v) == Type::I64 => {
                constant(n).filter(|n| (1..=3).contains(n) && constant(x).is_none()).map(|n| (x, n as u8))
            }
            _ => None,
        },
        _ => None,
    };
    let mut scaled: FastMap<Value, (Value, Value, u8)> = FastMap::default();
    let mut sums: Vec<(Value, Value, Value)> = Vec::new();
    let mut summed = vec![0u32; nv];
    for &b in &cfg.rpo {
        for &i in &f.blocks[b.index()].insts {
            let InstData::Binary { op: BinaryOp::Iadd, args: [x, y] } = *f.inst(i) else { continue };
            let r = f.results(i)[0];
            if f.value_type(r) != Type::I64 || constant(x).is_some() || constant(y).is_some() {
                continue;
            }
            if let Some((of, other)) = [(y, x), (x, y)].into_iter().find(|&(v, _)| shifted(v).is_some()) {
                summed[of.index()] += 1;
                sums.push((r, other, of));
            }
        }
    }
    for (r, other, of) in sums {
        let (x, n) = shifted(of).expect("a shifted value");
        if summed[of.index()] == uses[of.index()] {
            sunk[of.index()] = true;
            scaled.insert(r, (other, x, n));
        }
    }
    drop(summed);
    let small = |v: Value| constant(v).is_some_and(|c| (-(1i64 << 30)..1 << 30).contains(&(c as i64)));
    // A constant that no displacement holds has a register of its own where it is in several addresses.
    let mut lasting: Vec<(u64, u32)> = Vec::new();
    for &b in &cfg.rpo {
        for &i in &f.blocks[b.index()].insts {
            let InstData::Binary { op: BinaryOp::Iadd, args: [_, y] } = *f.inst(i) else { continue };
            let r = f.results(i)[0];
            if f.value_type(r) != Type::I64 || fits(y) || addressed[r.index()] != uses[r.index()] {
                continue;
            }
            let Some(bits) = constant(y) else { continue };
            match lasting.iter_mut().find(|x| x.0 == bits) {
                Some(x) => x.1 += 1,
                None => lasting.push((bits, 1)),
            }
        }
    }
    lasting.retain(|x| x.1 > 1);
    let lasts = |v: Value| constant(v).is_some_and(|c| lasting.iter().any(|x| x.0 == c));
    let made_at = |v: Value| match f.values[v.index()].def {
        ValueDef::Result(i, _) => inst_block[i.index()],
        ValueDef::Param(b, _) => Some(b),
        _ => None,
    };
    let single = |v: Value, b: Block| uses[v.index()] == 1 && user[v.index()].is_some_and(|u| inst_block[u.index()] == Some(b));
    for &b in &cfg.rpo {
        for &i in &f.blocks[b.index()].insts {
            let [r] = f.results(i) else { continue };
            let Some(u) = user[r.index()] else { continue };
            sunk[r.index()] |= match *f.inst(i) {
                InstData::IntCmp { .. } | InstData::FloatCmp { .. } => {
                    single(*r, b)
                        && matches!(f.inst(u),
                            InstData::Brif { cond, .. } | InstData::Select { cond, .. } | InstData::TrapIf { cond, .. } if cond == r)
                        || single(*r, b) && carried(f, u).is_some_and(|(c, _)| c == i)
                }
                // An address is computed by each load and store that uses it, unless that keeps
                // values for it that nothing else needs.
                InstData::Binary { op: BinaryOp::Iadd, args: [x, y] }
                    if f.value_type(*r) == Type::I64 && addressed[r.index()] == uses[r.index()] =>
                {
                    let [x, y] = scaled.get(r).map_or([x, y], |s| [s.0, s.1]);
                    // What an iteration does not make is there for the next one in any case.
                    let kept = |v: Value| uses[v.index()] > 1 || made_at(v).is_some_and(|m| cfg.loop_depth[m.index()] < cfg.loop_depth[b.index()]);
                    let near = depth[r.index()] <= cfg.loop_depth[b.index()];
                    single(*r, b) || near && lasts(y) || (uses[r.index()] <= 4 && (small(x) || small(y) || near && kept(x) && kept(y)))
                }
                _ => false,
            };
        }
    }
    // A branch on `a | b` or `a & b` with compares tests and branches for each instead of
    // materializing them (see the `Brif` lowering).
    let mut chains: FastMap<Value, Chain> = FastMap::default();
    for &b in &cfg.rpo {
        let Some(t) = f.terminator(b) else { continue };
        let InstData::Brif { cond, .. } = *f.inst(t) else { continue };
        if let Some((chain, gone)) = conditions(f, cond, &uses, &inst_block, b) {
            gone.into_iter().for_each(|v| sunk[v.index()] = true);
            chains.insert(cond, chain);
        }
    }
    let (pairs, settled) = number_pairs(f, cfg, &sunk);
    // What `a & b` is does not matter where only whether it is 0 does, or how a low byte compares.
    for &b in &cfg.rpo {
        for &i in &f.blocks[b.index()].insts {
            let InstData::Binary { op: BinaryOp::Band, args: [x, y] } = *f.inst(i) else { continue };
            let r = f.results(i)[0];
            if sunk[r.index()] || !single(r, b) || constant(x).is_some() {
                continue;
            }
            sunk[r.index()] = match *f.inst(user[r.index()].expect("a user")) {
                InstData::IntCmp { cc, args: [a, k] } if a == r => match constant(k) {
                    Some(0) if matches!(cc, IntCC::Eq | IntCC::Ne) => true,
                    Some(k) => k <= 0xff && constant(y) == Some(0xff),
                    None => false,
                },
                InstData::Brif { cond, .. } | InstData::Select { cond, .. } | InstData::TrapIf { cond, .. } => cond == r,
                _ => false,
            };
        }
    }
    // `((k >> s) & 1) ==/!= 0` feeding a sunk compare becomes `bt k, s` (see `bit_test`).
    for &b in &cfg.rpo {
        for &i in &f.blocks[b.index()].insts {
            let [r] = f.results(i) else { continue };
            if !sunk[r.index()] {
                continue;
            }
            if let Some((band, shift)) = bit_test_parts(f, i, &uses, &inst_block, b) {
                sunk[band.index()] = true;
                sunk[shift.index()] = true;
            }
        }
    }
    // What a store puts back where it was read, with nothing written in between, is changed there. A branch
    // on what it was takes the flags of that.
    let mut changes: FastMap<Inst, Change> = FastMap::default();
    let mut flags: FastMap<Value, CC> = FastMap::default();
    for &b in &cfg.rpo {
        let insts = &f.blocks[b.index()].insts;
        for (k, &i) in insts.iter().enumerate() {
            let InstData::Store { kind: kind @ (MemKind::I32 | MemKind::I64), addr, value, offset } = *f.inst(i) else { continue };
            let ValueDef::Result(sum, 0) = f.values[value.index()].def else { continue };
            let InstData::Binary { op, args: [x, y] } = *f.inst(sum) else { continue };
            let was = |v: Value| match f.values[v.index()].def {
                ValueDef::Result(l, 0) if inst_block[l.index()] == Some(b) && barriers[l.index()] == barriers[i.index()] && !sunk[v.index()] => {
                    matches!(*f.inst(l), InstData::Load { kind: from, addr: at, offset: off } if from == kind && at == addr && off == offset)
                }
                _ => false,
            };
            if !single(value, b) || sunk[value.index()] {
                continue;
            }
            let size = if kind == MemKind::I64 { Size::S64 } else { Size::S32 };
            if let Some((c, x)) = carried(f, sum) {
                let InstData::IntCmp { args: [_, most], .. } = *f.inst(c) else { continue };
                let below = f.results(c)[0];
                if was(x) && uses[x.index()] == 2 && uses[below.index()] == 1 && inst_block[c.index()] == Some(b) && fits(most) {
                    changes.insert(i, Change { op: AluOp::Adc, size, by: None, least: Some(most) });
                    [x, value, below].into_iter().for_each(|v| sunk[v.index()] = true);
                }
                continue;
            }
            let (op, x, y) = match op {
                BinaryOp::Isub => (AluOp::Sub, x, y),
                BinaryOp::Iadd if !was(x) => (AluOp::Add, y, x),
                BinaryOp::Iadd => (AluOp::Add, x, y),
                BinaryOp::Band => (AluOp::And, x, y),
                BinaryOp::Bor => (AluOp::Or, x, y),
                BinaryOp::Bxor => (AluOp::Xor, x, y),
                _ => continue,
            };
            let plain = !sunk[addr.index()]
                || matches!(f.values[addr.index()].def, ValueDef::Result(a, 0)
                    if matches!(*f.inst(a), InstData::Binary { args: [x, y], .. } if small(x) || small(y)));
            if x == y || !was(x) || !(fits(y) || plain && constant(y).is_none() && !sunk[y.index()]) {
                continue;
            }
            // `x - y` leaves how `x` compares with `y`.
            let mut left = None;
            if uses[x.index()] == 2 && matches!(op, AluOp::Sub | AluOp::Add) && fits(y) {
                let less = |k: u64| if op == AluOp::Sub { k } else { eval::iconst(f.value_type(y), (k as i64).wrapping_neg()) };
                let Some((&t, between)) = insts[k + 1..].split_last() else { continue };
                let InstData::Brif { cond, .. } = *f.inst(t) else { continue };
                let ValueDef::Result(c, 0) = f.values[cond.index()].def else { continue };
                let InstData::IntCmp { cc, args: [of, with] } = *f.inst(c) else { continue };
                let quiet = |i: &Inst| *i == c || matches!(f.inst(*i), InstData::Iconst { .. } | InstData::F32const { .. } | InstData::F64const { .. });
                let same = of == x && constant(with).is_some_and(|k| k != 0 && less(k) == constant(y).expect("a constant"));
                // A sum has another carry than the difference.
                let carry = matches!(cc, IntCC::Ult | IntCC::Ule | IntCC::Ugt | IntCC::Uge);
                // Nor do the two overflow alike for the least number, which is its own negative.
                let least = constant(with).is_some_and(|k| k.trailing_zeros() + 1 == f.value_type(y).bits());
                if !same || !single(cond, b) || !between.iter().all(quiet) || op == AluOp::Add && (carry || least) {
                    continue;
                }
                left = Some((cond, int_cc(cc)));
            } else if uses[x.index()] != 1 {
                continue;
            }
            changes.insert(i, Change { op, size, by: Some(y), least: None });
            sunk[x.index()] = true;
            sunk[value.index()] = true;
            if let Some((cond, cc)) = left {
                sunk[cond.index()] = true;
                flags.insert(cond, cc);
            }
        }
    }
    // A load for one instruction of its block is that one's operand, when nothing between them
    // writes. An instruction has one such operand, and its address no index when a register is the
    // other.
    let mut loads: Vec<Value> = Vec::new();
    let mut taken = vec![false; f.insts.len()];
    for &b in &cfg.rpo {
        for &i in &f.blocks[b.index()].insts {
            let InstData::Load { kind, addr, .. } = *f.inst(i) else { continue };
            let r = f.results(i)[0];
            if !single(r, b) || sunk[r.index()] {
                continue;
            }
            let u = user[r.index()].expect("a user");
            let mut at = u;
            while let [v] = f.results(at) {
                match user[v.index()] {
                    Some(next) if sunk[v.index()] && inst_block[next.index()] == Some(b) => at = next,
                    _ => break,
                }
            }
            if barriers[at.index()] != barriers[i.index()] || taken[u.index()] {
                continue;
            }
            let plain = !sunk[addr.index()]
                || matches!(f.values[addr.index()].def, ValueDef::Result(a, 0)
                    if matches!(*f.inst(a), InstData::Binary { args: [x, y], .. } if small(x) || small(y)));
            let whole = matches!(kind, MemKind::I32 | MemKind::I64);
            let real = matches!(kind, MemKind::F32 | MemKind::F64);
            let into = f.results(u).first().copied();
            let ok = match *f.inst(u) {
                InstData::IntCmp { args: [x, y], .. } if x != y => {
                    let other = if x == r { y } else { x };
                    match kind {
                        MemKind::I32U8 => constant(other).is_some_and(|k| k <= 0xff),
                        MemKind::I32U16 => constant(other).is_some_and(|k| k <= 0x7f),
                        _ => whole && (fits(other) || (constant(other).is_none() && plain && !sunk[other.index()])),
                    }
                }
                InstData::Binary { op: BinaryOp::Band, args: [x, y] } if into.is_some_and(|v| sunk[v.index()]) => {
                    // (Not the comparison of a low byte.)
                    let zero = match *f.inst(user[into.expect("a result").index()].expect("a user")) {
                        InstData::IntCmp { cc, args: [_, k] } => constant(k) == Some(0) && matches!(cc, IntCC::Eq | IntCC::Ne),
                        _ => true,
                    };
                    x == r && fits(y) && zero && (whole || kind == MemKind::I32U8)
                }
                InstData::Binary { op, args: [x, y] } if x != y && !into.is_some_and(|v| sunk[v.index()]) => {
                    let other = if x == r { y } else { x };
                    match op {
                        BinaryOp::Iadd | BinaryOp::Band | BinaryOp::Bor | BinaryOp::Bxor => {
                            whole && plain && constant(other).is_none() && !sunk[other.index()]
                        }
                        BinaryOp::Isub => whole && plain && y == r && constant(x).is_none(),
                        BinaryOp::Fadd | BinaryOp::Fsub | BinaryOp::Fmul | BinaryOp::Fdiv => real && y == r && constant(x).is_none(),
                        _ => false,
                    }
                }
                InstData::Brif { cond, .. } => cond == r && matches!(kind, MemKind::I32 | MemKind::I32U8 | MemKind::I32U16),
                InstData::Convert { op: ConvOp::Sext, .. } => kind == MemKind::I32,
                InstData::Convert { op: ConvOp::FromSint, .. } => whole,
                InstData::FloatCmp { cc, args: [x, y] } if x != y => {
                    real && match cc {
                        FloatCC::Eq | FloatCC::Ne => true,
                        FloatCC::Gt | FloatCC::Ge => y == r,
                        FloatCC::Lt | FloatCC::Le => x == r,
                    }
                }
                _ => false,
            };
            if ok {
                taken[u.index()] = true;
                loads.push(r);
            }
        }
    }
    for r in loads {
        sunk[r.index()] = true;
    }

    // The bits of a number, but the usual ones of a NaN: made in one, and where they are only stored
    // with the store.
    for &b in &cfg.rpo {
        for &i in &f.blocks[b.index()].insts {
            let InstData::Select { if_true, .. } = *f.inst(i) else { continue };
            let r = f.results(i)[0];
            if crate::opt::usual_nan(f, r).is_none() {
                continue;
            }
            let bits = f.resolve(if_true);
            sunk[bits.index()] |= uses[bits.index()] == 1;
            let stored = user[r.index()].is_some_and(|u| {
                inst_block[u.index()] == Some(b)
                    && matches!(*f.inst(u), InstData::Store { kind: MemKind::I64, addr, value, .. } if f.resolve(value) == r && f.resolve(addr) != r)
            });
            sunk[r.index()] |= uses[r.index()] == 1 && stored;
        }
    }

    let entry = f.entry();
    let pre_entry = !cfg.preds[entry.index()].is_empty();
    let (order, mut cold) = crate::cfg::native_layout(f, cfg);
    // Cold calls can save live caller-saved registers, except for vectors
    // which would need wider save slots.
    if f.values.iter().any(|v| v.ty == Type::V128) {
        cold.fill(false);
    }
    let often = crate::cfg::frequencies(f, cfg, |b| cold[b.index()]);
    let mut bmap = vec![usize::MAX; f.blocks.len()];
    for (i, &b) in order.iter().enumerate() {
        bmap[b.index()] = i + pre_entry as usize;
    }

    let mut l = Lower {
        f,
        abi,
        own: abi.own(),
        feat,
        // About one and a half machine instructions per IR instruction.
        vc: VCode::with_capacity(f.insts.len() + f.insts.len() / 2 + 16),
        vregs: vec![None; nv],
        alias,
        sunk,
        scaled,
        block_start: 0,
        chains,
        pairs,
        settled,
        changes,
        flags,
        lasting: Vec::new(),
        bmap,
        outgoing: 0,
        has_traps: false,
        near: Vec::new(),
    };

    if pre_entry {
        let params: Vec<VReg> = f.blocks[entry.index()]
            .params
            .iter()
            .map(|&p| l.vc.new_vreg(class_of(f.value_type(p))))
            .collect();
        l.args(&params);
        l.keep(&lasting);
        let args = params.clone();
        l.vc.insts.push(MInst::Jmp { target: 1, args });
        l.vc.blocks.push(VBlock {
            params: Vec::new(),
            start: 0,
            end: l.vc.insts.len(),
            succs: vec![1],
            often: 1.0,
            cold: false,
        });
    }

    let mut before = None;
    for &b in &order {
        let start = l.vc.insts.len();
        l.block_start = start;
        // What the only way here has in registers is still there.
        if before.is_none_or(|before| cfg.preds[b.index()][..] != [before]) {
            l.near.clear();
        }
        before = Some(b);
        let bparams = f.blocks[b.index()].params.clone();
        let params = if b == entry && !pre_entry {
            let targets: Vec<VReg> = bparams.iter().map(|&p| l.vreg(p)).collect();
            l.args(&targets);
            l.keep(&lasting);
            Vec::new()
        } else {
            bparams.iter().map(|&p| l.vreg(p)).collect()
        };
        for &i in &f.blocks[b.index()].insts {
            l.inst(i)?;
        }
        let only = match f.terminator(b).map(|t| f.inst(t)) {
            Some(InstData::Brif { cond, .. }) => l.settled.get(cond).copied(),
            _ => None,
        };
        let succs = f.successors(b).filter(|&s| only.is_none_or(|to| s == to)).map(|s| l.bmap[s.index()]).collect();
        l.vc.blocks.push(VBlock {
            params,
            start,
            end: l.vc.insts.len(),
            succs,
            often: often[b.index()],
            cold: cold[b.index()],
        });
    }

    Ok(Lowered {
        vcode: l.vc,
        outgoing: l.outgoing,
        has_traps: l.has_traps,
    })
}

/// The constant `v` is.
fn constant(f: &Function, v: Value) -> Option<i64> {
    match f.values[v.index()].def {
        ValueDef::Result(i, 0) => match *f.inst(i) {
            InstData::Iconst { imm, .. } => Some(imm),
            _ => None,
        },
        _ => None,
    }
}

/// The compare in the sum `at` of its first operand and one more where that is below a constant,
/// unsigned: the compare leaves this in the carry.
fn carried(f: &Function, at: Inst) -> Option<(Inst, Value)> {
    let InstData::Binary { op: BinaryOp::Iadd, args: [x, y] } = *f.inst(at) else { return None };
    let below = |v: Value, of: Value| match f.values[v.index()].def {
        ValueDef::Result(i, 0) => match *f.inst(i) {
            InstData::IntCmp { cc: IntCC::Ult, args: [low, most] } if low == of && constant(f, most).is_some() => Some(i),
            InstData::IntCmp { cc: IntCC::Ne, args: [low, most] } if low == of && constant(f, most) == Some(-1) => Some(i),
            _ => None,
        },
        _ => None,
    };
    if constant(f, x).is_some() || constant(f, y).is_some() {
        return None;
    }
    below(y, x).map(|c| (c, x)).or_else(|| below(x, y).map(|c| (c, y)))
}

/// What a branch on `cond`, `x & y` or `x | y` of conditions which may be more such, tests one after the
/// other instead of computing it, with the values nothing computes then.
fn conditions(f: &Function, cond: Value, uses: &[u32], inst_block: &[Option<Block>], b: Block) -> Option<(Chain, Vec<Value>)> {
    /// The most tests for one branch.
    const MOST: usize = 5;
    let local = |v: Value| match f.values[v.index()].def {
        ValueDef::Result(i, 0) if uses[v.index()] == 1 && inst_block[i.index()] == Some(b) => Some(f.inst(i)),
        _ => None,
    };
    let &InstData::Binary { op: op @ (BinaryOp::Band | BinaryOp::Bor), .. } = local(cond)? else { return None };
    let (mut todo, mut tests, mut gone, mut compares) = (vec![cond], Vec::new(), Vec::new(), 0);
    while let Some(v) = todo.pop() {
        match local(v) {
            Some(&InstData::Binary { op: of, args: [x, y] }) if of == op && x != y => {
                gone.push(v);
                todo.extend([y, x]);
            }
            Some(InstData::IntCmp { .. } | InstData::FloatCmp { .. }) => {
                gone.push(v);
                tests.push(v);
                compares += 1;
            }
            _ if crate::opt::const_of(f, v).is_none() && (op == BinaryOp::Bor || crate::opt::is_truth(f, v, 4)) => tests.push(v),
            _ => return None,
        }
        if tests.len() + todo.len() > MOST {
            return None;
        }
    }
    (tests.len() > 1 && compares > 0).then_some((Chain { all: op == BinaryOp::Band, tests }, gone))
}

/// The number `v` tells to be no NaN, the only thing that it does.
fn told_number(f: &Function, v: Value, sunk: &[bool]) -> Option<Value> {
    let ValueDef::Result(i, 0) = f.values[v.index()].def else { return None };
    match *f.inst(i) {
        InstData::FloatCmp { cc: FloatCC::Eq, args: [x, y] } if x == y && sunk[v.index()] => Some(x),
        _ => None,
    }
}

/// `x` and `y` in the order in which `to` compares them, if it does.
fn compared_order(f: &Function, (x, y): (Value, Value), to: Block) -> (Value, Value) {
    let swaps = f.blocks[to.index()].insts.iter().find_map(|&i| match *f.inst(i) {
        InstData::FloatCmp { cc, args } if args == [x, y] || args == [y, x] => Some((args == [y, x]) != matches!(cc, FloatCC::Lt | FloatCC::Le)),
        _ => None,
    });
    if swaps == Some(true) { (y, x) } else { (x, y) }
}

/// Two branches in a row on whether a number is no NaN, which lead to the same where it is one: a single
/// comparison of the two tells that of both. The numbers by the condition of the first branch, and by that of
/// the second one where it always goes then.
fn number_pairs(f: &Function, cfg: &Cfg, sunk: &[bool]) -> (FastMap<Value, (Value, Value)>, FastMap<Value, Block>) {
    let (mut pairs, mut settled) = (FastMap::default(), FastMap::default());
    let end = |mut b: Block| {
        for _ in 0..4 {
            match f.blocks[b.index()].insts[..] {
                [i] if f.blocks[b.index()].params.is_empty() => match f.inst(i) {
                    InstData::Jump { dest } if dest.args.is_empty() => b = dest.block,
                    _ => break,
                },
                _ => break,
            }
        }
        b
    };
    let branch = |b: Block| match f.inst(f.terminator(b)?) {
        InstData::Brif { cond, then, else_, .. } => Some((*cond, told_number(f, *cond, sunk)?, then.block, else_.block)),
        _ => None,
    };
    for &b in &cfg.rpo {
        let Some((cond, x, next, other)) = branch(b).filter(|t| !settled.contains_key(&t.0)) else { continue };
        if cfg.preds[next.index()].len() != 1 || f.blocks[next.index()].insts.len() != 2 {
            continue;
        }
        let Some((again, y, then, or)) = branch(next) else { continue };
        if f.value_type(x) == f.value_type(y) && end(other) == end(or) {
            pairs.insert(cond, compared_order(f, (x, y), then));
            settled.insert(again, then);
        }
    }
    (pairs, settled)
}

/// What a store does to what is in its place.
struct Change {
    op: AluOp,
    size: Size,
    by: Option<Value>,
    /// Only where it is below this one, without a sign.
    least: Option<Value>,
}

/// Conditions a branch takes when all or one of them holds.
struct Chain {
    all: bool,
    tests: Vec<Value>,
}

/// The single-use `band = shift & 1` and `shift = k >> s` (Ushr) of a compare `cmp` of the
/// form `band ==/!= 0`, all in block `b`: the values a `bt` replaces.
fn bit_test_parts(
    f: &Function,
    cmp: Inst,
    uses: &[u32],
    inst_block: &[Option<Block>],
    b: Block,
) -> Option<(Value, Value)> {
    let InstData::IntCmp {
        cc: IntCC::Eq | IntCC::Ne,
        args: [x, zero],
    } = *f.inst(cmp)
    else {
        return None;
    };
    let def = |v: Value| match f.values[v.index()].def {
        ValueDef::Result(i, 0) if uses[v.index()] == 1 && inst_block[i.index()] == Some(b) => {
            Some(f.inst(i))
        }
        _ => None,
    };
    let is_const = |v: Value, k: i64| {
        matches!(f.values[v.index()].def, ValueDef::Result(i, 0)
            if matches!(f.inst(i), InstData::Iconst { imm, .. } if *imm == k))
    };
    if !is_const(zero, 0) {
        return None;
    }
    let InstData::Binary {
        op: BinaryOp::Band,
        args: [l, r],
    } = *def(x)?
    else {
        return None;
    };
    let shift = if is_const(r, 1) {
        l
    } else if is_const(l, 1) {
        r
    } else {
        return None;
    };
    match def(shift)? {
        InstData::Binary {
            op: BinaryOp::Ushr, ..
        } => Some((x, shift)),
        _ => None,
    }
}

impl Lower<'_> {
    fn push(&mut self, i: MInst) {
        self.vc.insts.push(i);
    }

    /// Have the constants of `lasting` in registers all along.
    fn keep(&mut self, lasting: &[(u64, u32)]) {
        for &(imm, _) in lasting {
            let dst = self.fresh(Type::I64);
            self.push(MInst::MovImm { size: Size::S64, dst, imm });
            self.lasting.push((imm, dst));
        }
    }

    fn ty(&self, v: Value) -> Type {
        self.f.value_type(v)
    }

    fn vreg(&mut self, v: Value) -> VReg {
        let v = self.alias[v.index()];
        if let Some(r) = self.vregs[v.index()] {
            return r;
        }
        let r = self.vc.new_vreg(class_of(self.ty(v)));
        self.vregs[v.index()] = Some(r);
        r
    }

    fn fresh(&mut self, t: Type) -> VReg {
        self.vc.new_vreg(class_of(t))
    }

    fn def(&self, v: Value) -> Option<&InstData> {
        match self.f.values[self.alias[v.index()].index()].def {
            ValueDef::Result(i, 0) => Some(self.f.inst(i)),
            _ => None,
        }
    }

    /// The constant bits of an integer constant (normalized to its type).
    fn iconst(&self, v: Value) -> Option<u64> {
        match self.def(v) {
            Some(InstData::Iconst { ty, imm }) => Some(eval::iconst(*ty, *imm)),
            _ => None,
        }
    }

    /// `v` as the `imm32` of a `size` operation.
    fn imm(&self, v: Value, size: Size) -> Option<i32> {
        let bits = self.iconst(v)?;
        match size {
            Size::S32 => Some(bits as u32 as i32),
            Size::S64 => i32::try_from(bits as i64).ok(),
        }
    }

    /// Signed division (`rem`: remainder) of `a` by a constant `b` other than 0, 1, -1 and the
    /// least integer, as a multiply-high (see [`crate::divmagic`]) into `dst`; `false`, emitting
    /// nothing, for any other divisor.
    fn sdiv_const(&mut self, rem: bool, size: Size, a: Value, b: Value, dst: VReg) -> bool {
        let Some(bits) = self.iconst(b) else { return false };
        let (d, wide) = match size {
            Size::S32 => (bits as u32 as i32 as i64, false),
            Size::S64 => (bits as i64, true),
        };
        let min = if wide { i64::MIN } else { i32::MIN as i64 };
        if matches!(d, -1..=1) || d == min {
            return false;
        }
        let (m, s) = if wide {
            crate::divmagic::signed64(d)
        } else {
            let (m, s) = crate::divmagic::signed32(d as i32);
            (m as i64, s)
        };
        let n = self.use_val(a);
        let mreg = self.fresh(Type::I64);
        self.push(MInst::MovImm { size: Size::S64, dst: mreg, imm: if wide { m as u64 } else { m as u32 as u64 } });
        let q = self.fresh(Type::I64);
        self.push(MInst::MulHi { signed: true, size, a: n, b: mreg, dst: q });
        if d > 0 && m < 0 {
            self.push(MInst::Alu { op: AluOp::Add, size, dst: q, src: RegImm::Reg(n) });
        } else if d < 0 && m > 0 {
            self.push(MInst::Alu { op: AluOp::Sub, size, dst: q, src: RegImm::Reg(n) });
        }
        if s > 0 {
            self.push(MInst::ShiftImm { op: ShiftOp::Sar, size, dst: q, amt: s as u8 });
        }
        let sign = self.fresh(Type::I64);
        self.push(MInst::Mov { size, dst: sign, src: q });
        self.push(MInst::ShiftImm { op: ShiftOp::Shr, size, dst: sign, amt: if wide { 63 } else { 31 } });
        if !rem {
            self.push(MInst::Mov { size, dst, src: q });
            self.push(MInst::Alu { op: AluOp::Add, size, dst, src: RegImm::Reg(sign) });
            return true;
        }
        self.push(MInst::Alu { op: AluOp::Add, size, dst: q, src: RegImm::Reg(sign) });
        let p = self.fresh(Type::I64);
        match i32::try_from(d) {
            Ok(k) => self.push(MInst::Imul3 { size, dst: p, src: q, imm: k }),
            Err(_) => {
                let dreg = self.fresh(Type::I64);
                self.push(MInst::MovImm { size: Size::S64, dst: dreg, imm: d as u64 });
                self.push(MInst::Mov { size, dst: p, src: q });
                self.push(MInst::Imul { size, dst: p, src: dreg });
            }
        }
        self.push(MInst::Mov { size, dst, src: n });
        self.push(MInst::Alu { op: AluOp::Sub, size, dst, src: RegImm::Reg(p) });
        true
    }

    /// `v` in a virtual register, rematerializing constants at the use.
    fn use_val(&mut self, v: Value) -> VReg {
        match self.def(v).cloned() {
            Some(InstData::Iconst { .. })
            | Some(InstData::F32const { .. })
            | Some(InstData::F64const { .. }) => {
                let wide = self.iconst(v).filter(|&bits| u32::try_from(bits).is_err() && i32::try_from(bits as i64).is_err());
                let now = self.vc.insts.len();
                if let Some(kept) = wide.and_then(|bits| self.lasting.iter().find(|x| x.0 == bits)) {
                    return kept.1;
                }
                if let Some(known) = wide.and_then(|bits| self.near.iter_mut().find(|n| n.0 == bits)) {
                    if now - known.2 <= NEAR {
                        known.2 = now;
                        return known.1;
                    }
                }
                let r = self.fresh(self.ty(self.alias[v.index()]));
                self.copy_into(r, v);
                if let Some(bits) = wide {
                    self.near.retain(|n| n.0 != bits);
                    self.near.push((bits, r, now));
                }
                r
            }
            _ => self.vreg(v),
        }
    }

    /// `dst = v`
    fn copy_into(&mut self, dst: VReg, v: Value) {
        match self.def(v).cloned() {
            Some(InstData::Iconst { .. }) => {
                let imm = self.iconst(v).unwrap();
                self.push(MInst::MovImm {
                    size: Size::S64,
                    dst,
                    imm,
                });
            }
            Some(InstData::F32const { bits }) => self.push(MInst::XmmConst {
                double: false,
                dst,
                bits: bits as u64,
            }),
            Some(InstData::F64const { bits }) => self.push(MInst::XmmConst {
                double: true,
                dst,
                bits,
            }),
            _ => {
                let src = self.vreg(v);
                if self.ty(v).is_float() || self.ty(v) == Type::V128 {
                    self.push(MInst::XmmMov {
                        double: true,
                        dst,
                        src,
                    });
                } else {
                    self.push(MInst::Mov {
                        size: Size::S64,
                        dst,
                        src,
                    });
                }
            }
        }
    }

    fn reg_imm(&mut self, v: Value, size: Size) -> RegImm {
        match self.imm(v, size) {
            Some(i) => RegImm::Imm(i),
            None => match self.iconst(v) {
                Some(bits) if size == Size::S64 => RegImm::Wide(bits as u64),
                _ => RegImm::Reg(self.use_val(v)),
            },
        }
    }

    /// Function entry: move parameters from their ABI locations into `targets`, normalizing
    /// I32 parameters (the ABI leaves their upper halves undefined).
    fn args(&mut self, targets: &[VReg]) {
        let tys = self.f.sig.params.clone();
        let (locs, _) = arg_locs(self.abi_of(&self.f.sig), &tys);
        let mut regs = Vec::new();
        let mut stack = Vec::new();
        let mut post = Vec::new();
        for (i, (&t, loc)) in tys.iter().zip(locs).enumerate() {
            let d = if t == Type::I32 {
                let tmp = self.fresh(t);
                post.push(MInst::Mov {
                    size: Size::S32,
                    dst: targets[i],
                    src: tmp,
                });
                tmp
            } else {
                targets[i]
            };
            match loc {
                ArgLoc::Reg(r) => regs.push((d, r)),
                ArgLoc::Stack(off) => stack.push((d, 16 + off)),
            }
        }
        self.push(MInst::Args { regs, stack });
        for m in post {
            self.push(m);
        }
    }

    /// The width and the address of the load `v` when the instruction that uses it does the loading.
    fn loaded(&mut self, v: Value) -> Option<(u8, Amode)> {
        let ValueDef::Result(i, 0) = self.f.values[v.index()].def else { return None };
        let InstData::Load { kind, addr, offset } = *self.f.inst(i) else { return None };
        self.sunk[v.index()].then(|| (kind.bytes() as u8, self.amode(addr, offset)))
    }

    /// `a cc 0`, in the zero and sign flags.
    fn test(&mut self, size: Size, a: VReg, cc: CC) -> CC {
        // Those of a sum that overflowed have its sign, too.
        let signed = match cc {
            CC::E | CC::NE => Some(cc),
            CC::L => Some(CC::S),
            CC::GE => Some(CC::NS),
            _ => None,
        };
        if let (Some(cc), Some(MInst::Lea { size: s, dst, addr: Amode { base, index: None, disp, .. } })) = (signed, self.vc.insts[self.block_start..].last()) {
            if *s == size && *dst == a {
                let (src, disp) = (*base, *disp);
                self.vc.insts.pop();
                self.push(MInst::Mov { size, dst: a, src });
                let (op, imm) = if disp < 0 && disp != i32::MIN { (AluOp::Sub, -disp) } else { (AluOp::Add, disp) };
                self.push(MInst::Alu { op, size, dst: a, src: RegImm::Imm(imm) });
                return cc;
            }
        }
        let done = match self.vc.insts[self.block_start..].last() {
            Some(MInst::Alu { op, size: s, dst, .. }) if *s == size && *dst == a => {
                if let Some(cc) = signed {
                    return cc;
                }
                matches!(op, AluOp::And | AluOp::Or | AluOp::Xor)
            }
            _ => false,
        };
        if !done {
            self.push(MInst::Test { size, a, b: a });
        }
        cc
    }

    /// Whether `x & y` is 0 (`Eq`) or not, which is not computed itself.
    fn mask_test(&mut self, cc: IntCC, x: Value, y: Value) -> CC {
        let size = size_of(self.ty(x));
        match self.imm(y, size) {
            Some(imm) => match self.loaded(x) {
                Some((1, addr)) => self.push(MInst::TestMem { bytes: 1, addr, imm: imm & 0xff }),
                Some((bytes, addr)) => self.push(MInst::TestMem { bytes, addr, imm }),
                None => {
                    let a = self.use_val(x);
                    self.push(MInst::TestImm { size, a, imm });
                }
            },
            None => {
                let (a, b) = (self.use_val(x), self.use_val(y));
                self.push(MInst::Test { size, a, b });
            }
        }
        int_cc(cc)
    }

    fn int_cmp(&mut self, cc: IntCC, a: Value, b: Value) -> CC {
        let size = size_of(self.ty(a));
        // Of numbers that are not negative.
        let unsigned = |cc: IntCC| match cc {
            IntCC::Slt => IntCC::Ult,
            IntCC::Sle => IntCC::Ule,
            IntCC::Sgt => IntCC::Ugt,
            IntCC::Sge => IntCC::Uge,
            cc => cc,
        };
        if self.sunk[a.index()] {
            if let Some(InstData::Binary { args: [l, r], .. }) = self.def(a).cloned() {
                // `((k >> s) & 1) cc 0`, with `a` and the shift sunk by `bit_test_parts`.
                let shift = if self.iconst(r) == Some(1) { l } else { r };
                if self.sunk[shift.index()] {
                    if let Some(InstData::Binary { args: [k, s], .. }) = self.def(shift).cloned() {
                        let base = self.use_val(k);
                        let bit = self.use_val(s);
                        self.push(MInst::Bt { size, base, bit });
                        return if cc == IntCC::Ne { CC::B } else { CC::AE };
                    }
                }
                let k = self.iconst(b).expect("a constant");
                if k == 0 && matches!(cc, IntCC::Eq | IntCC::Ne) {
                    return self.mask_test(cc, l, r);
                }
                let a = self.use_val(l);
                self.push(MInst::CmpByte { a, imm: k as u8 });
                return int_cc(unsigned(cc));
            }
        }
        for (cc, m, other) in [(cc, a, b), (cc.swap(), b, a)] {
            if let Some((bytes, addr)) = self.loaded(m) {
                let b = match self.imm(other, size) {
                    Some(i) => RegImm::Imm(i),
                    None => RegImm::Reg(self.use_val(other)),
                };
                self.push(MInst::CmpMem { bytes, addr, b });
                return int_cc(if bytes < 4 { unsigned(cc) } else { cc });
            }
        }
        if self.imm(b, size) == Some(0) {
            let r = self.use_val(a);
            self.test(size, r, int_cc(cc))
        } else if let Some(i) = self.imm(b, size) {
            let r = self.use_val(a);
            self.push(MInst::Cmp {
                size,
                a: r,
                b: RegImm::Imm(i),
            });
            int_cc(cc)
        } else if let Some(i) = self.imm(a, size) {
            let r = self.use_val(b);
            self.push(MInst::Cmp {
                size,
                a: r,
                b: RegImm::Imm(i),
            });
            int_cc(cc.swap())
        } else {
            let (cc, a, b) = if self.iconst(a).is_some() { (cc.swap(), b, a) } else { (cc, a, b) };
            if size == Size::S64 && self.iconst(b) == Some(1 << 63) && matches!(cc, IntCC::Eq | IntCC::Ne) {
                // One less than the least integer overflows, than no other.
                let a = self.use_val(a);
                self.push(MInst::Cmp { size, a, b: RegImm::Imm(1) });
                return if cc == IntCC::Eq { CC::O } else { CC::NO };
            }
            let a = self.use_val(a);
            let b = self.reg_imm(b, size);
            self.push(MInst::Cmp { size, a, b });
            int_cc(cc)
        }
    }

    fn float_cmp(&mut self, cc: FloatCC, a: Value, b: Value) -> CC {
        let double = self.ty(a) == Type::F64;
        let same = self.alias[a.index()] == self.alias[b.index()];
        let (x, y, c) = match cc {
            FloatCC::Eq if same => (a, a, CC::NP),
            FloatCC::Ne if same => (a, a, CC::P),
            FloatCC::Eq => (a, b, CC::FEq),
            FloatCC::Ne => (a, b, CC::FNe),
            FloatCC::Gt => (a, b, CC::A),
            FloatCC::Ge => (a, b, CC::AE),
            FloatCC::Lt => (b, a, CC::A),
            FloatCC::Le => (b, a, CC::AE),
        };
        let bits = |v: Value| match self.def(v) {
            Some(InstData::F64const { bits }) => Some(*bits),
            Some(InstData::F32const { bits }) => Some((*bits).into()),
            _ => None,
        };
        let sides = [(x, y), (y, x)];
        let fixed = sides.iter().take(if matches!(c, CC::FEq | CC::FNe) { 2 } else { 1 }).find_map(|&(x, y)| bits(y).filter(|_| bits(x).is_none()).map(|bits| (x, bits)));
        if let Some((x, bits)) = fixed.filter(|_| !sides.iter().any(|s| self.sunk[s.0.index()])) {
            let a = self.use_val(x);
            self.push(MInst::UcomisConst { double, a, bits });
            return c;
        }
        for (x, y) in sides {
            if let Some((_, addr)) = self.loaded(y) {
                let a = self.use_val(x);
                self.push(MInst::UcomisMem { double, a, addr });
                return c;
            }
        }
        let ra = self.use_val(x);
        let rb = self.use_val(y);
        self.push(MInst::Ucomis {
            double,
            a: ra,
            b: rb,
        });
        c
    }

    /// Set the flags for `cond != 0` and return the condition to test. Nothing that clobbers
    /// flags may be emitted between this and the consumer.
    /// `result = args[0] op args[1]`, leaving OF set on signed overflow.
    fn checked(&mut self, op: CheckedOp, args: [Value; 2], result: Value) {
        let size = size_of(self.ty(args[0]));
        let dst = self.vreg(result);
        if op == CheckedOp::ImulOv {
            let src = self.use_val(args[1]);
            self.copy_into(dst, args[0]);
            self.push(MInst::Imul { size, dst, src });
            return;
        }
        let src = self.reg_imm(args[1], size);
        self.copy_into(dst, args[0]);
        self.push(MInst::Alu {
            op: if op == CheckedOp::IaddOv {
                AluOp::Add
            } else {
                AluOp::Sub
            },
            size,
            dst,
            src,
        });
    }

    fn cond(&mut self, cond: Value) -> CC {
        if let Some(cc) = self.flags.remove(&cond) {
            return cc;
        }
        if self.sunk[cond.index()] {
            if let ValueDef::Result(i, 1) = self.f.values[cond.index()].def {
                if let InstData::CheckedBinary { op, args } = *self.f.inst(i) {
                    self.checked(op, args, self.f.results(i)[0]);
                    return CC::O;
                }
            }
            match self.def(cond).cloned() {
                Some(InstData::IntCmp { cc, args }) => return self.int_cmp(cc, args[0], args[1]),
                Some(InstData::FloatCmp { cc, args }) => {
                    return self.float_cmp(cc, args[0], args[1])
                }
                Some(InstData::Binary { op: BinaryOp::Band, args: [x, y] }) => return self.mask_test(IntCC::Ne, x, y),
                _ => {}
            }
            if let Some((bytes, addr)) = self.loaded(cond) {
                self.push(MInst::CmpMem { bytes, addr, b: RegImm::Imm(0) });
                return CC::NE;
            }
        }
        let r = self.use_val(cond);
        self.test(Size::S32, r, CC::NE)
    }

    /// The memory operand of a load or store at `addr`.
    fn amode(&mut self, addr: Value, offset: i32) -> Amode {
        let plain = |base, disp| Amode { base, index: None, scale: 0, disp };
        if self.sunk[addr.index()] {
            if let Some(&(base, index, scale)) = self.scaled.get(&addr) {
                return Amode { base: self.use_val(base), index: Some(self.use_val(index)), scale, disp: offset };
            }
            if let Some(InstData::Binary { args: [a, b], .. }) = self.def(addr).cloned() {
                for (x, y) in [(a, b), (b, a)] {
                    if let Some(disp) = self.imm(y, Size::S64).and_then(|i| i.checked_add(offset)) {
                        return plain(self.use_val(x), disp);
                    }
                }
                return Amode { base: self.use_val(a), index: Some(self.use_val(b)), scale: 0, disp: offset };
            }
        }
        if let Some(bits) = self.iconst(addr).filter(|&bits| i32::try_from(bits as i64).is_err()) {
            let now = self.vc.insts.len();
            let from = |other: u64| i32::try_from((bits.wrapping_sub(other) as i64).checked_add(offset.into())?).ok();
            if let Some((known, disp)) = self.near.iter_mut().filter(|n| now - n.2 <= NEAR).find_map(|n| from(n.0).map(|disp| (n, disp))) {
                known.2 = now;
                return plain(known.1, disp);
            }
        }
        plain(self.use_val(addr), offset)
    }

    fn abi_of(&self, sig: &Signature) -> &Abi {
        if sig.own { &self.own } else { self.abi }
    }

    fn call(
        &mut self,
        sig: &Signature,
        target: CallTarget,
        args: &[Value],
        results: &[Value],
    ) -> Result<(), String> {
        if sig.results.len() > 1 {
            return Err("x64: calls with multiple results are not supported".into());
        }
        let vals: Vec<VReg> = args.iter().map(|&a| self.use_val(a)).collect();
        let (locs, size) = arg_locs(self.abi_of(sig), &sig.params);
        self.outgoing = self.outgoing.max(size);
        let mut reg_args = Vec::new();
        let mut stack_args = Vec::new();
        for (v, loc) in vals.into_iter().zip(locs) {
            match loc {
                ArgLoc::Reg(r) => reg_args.push((v, r)),
                ArgLoc::Stack(off) => stack_args.push((v, off)),
            }
        }
        let mut rets = Vec::new();
        let mut post = None;
        if let (Some(&t), Some(&r)) = (sig.results.first(), results.first()) {
            let dst = self.vreg(r);
            if t == Type::I32 {
                let tmp = self.fresh(t);
                rets.push((tmp, ret_reg(t)));
                post = Some(MInst::Mov {
                    size: Size::S32,
                    dst,
                    src: tmp,
                });
            } else {
                rets.push((dst, ret_reg(t)));
            }
        }
        self.near.clear();
        self.push(MInst::Call(Box::new(CallInfo {
            target,
            reg_args,
            stack_args,
            rets,
            clobbers: self.abi_of(sig).call_clobbers,
        })));
        if let Some(m) = post {
            self.push(m);
        }
        Ok(())
    }

    fn inst(&mut self, i: Inst) -> Result<(), String> {
        let f = self.f;
        let data = f.inst(i);
        let res = f.results(i);
        if let [r] = res {
            if self.sunk[r.index()] {
                return Ok(());
            }
        }
        match data {
            InstData::Prefetch { addr, offset } => {
                let addr = self.amode(*addr, *offset);
                self.push(MInst::Prefetch { addr });
            }
            InstData::Vzero => {
                let dst = self.vreg(res[0]);
                self.push(MInst::XmmConst {
                    double: true,
                    dst,
                    bits: 0,
                });
            }
            InstData::VectorBinary { op, args } => {
                self.vector(*op, args[0], args[1], res[0]);
            }
            InstData::Vconst { lo, hi } => {
                let dst = self.vreg(res[0]);
                self.push(MInst::VConst { dst, lo: *lo, hi: *hi });
            }
            InstData::Vsplat { lane, arg } => {
                let dst = self.vreg(res[0]);
                let src = self.use_val(*arg);
                let value = self.fresh(Type::V128);
                match lane {
                    Lane::I32 => self.push(MInst::GprToXmm {
                        size: Size::S32,
                        dst: value,
                        src,
                    }),
                    _ => self.push(MInst::XmmMov {
                        double: true,
                        dst: value,
                        src,
                    }),
                }
                // PSHUFD broadcasting lane 0 (or lanes 0-1 for F64).
                let imm = if *lane == Lane::F64 { 0x44 } else { 0 };
                self.packed(0x70, Some(imm), value, value);
                self.push(MInst::XmmMov {
                    double: true,
                    dst,
                    src: value,
                });
            }
            InstData::Vextract { lane, idx, arg } => {
                let dst = self.vreg(res[0]);
                let src = self.use_val(*arg);
                let value = self.vector_copy(src);
                let imm = match lane {
                    Lane::F64 => [0x44, 0xee][*idx as usize],
                    _ => *idx * 0x55,
                };
                if imm != 0 {
                    self.packed(0x70, Some(imm), value, value);
                }
                match lane {
                    Lane::I32 => self.push(MInst::XmmToGpr {
                        size: Size::S32,
                        dst,
                        src: value,
                    }),
                    _ => self.push(MInst::XmmMov {
                        double: true,
                        dst,
                        src: value,
                    }),
                }
            }
            InstData::Iconst { .. } | InstData::F32const { .. } | InstData::F64const { .. } => {}
            InstData::SymbolAddr { id } => {
                let dst = self.vreg(res[0]);
                self.push(MInst::SymbolAddr { dst, id: *id });
            }
            InstData::Unary { op, arg } => self.unary(*op, *arg, res[0])?,
            InstData::Binary { op, args } => self.binary(*op, args[0], args[1], res[0])?,
            InstData::CheckedBinary { op, args } => {
                if self.sunk[res[1].index()] {
                    return Ok(());
                }
                self.checked(*op, *args, res[0]);
                let flag = self.vreg(res[1]);
                self.push(MInst::Setcc {
                    cc: CC::O,
                    dst: flag,
                });
            }
            InstData::IntCmp { cc, args } => {
                let dst = self.vreg(res[0]);
                let cc = self.int_cmp(*cc, args[0], args[1]);
                self.push(MInst::Setcc { cc, dst });
            }
            InstData::FloatCmp { cc, args } => {
                let dst = self.vreg(res[0]);
                let cc = self.float_cmp(*cc, args[0], args[1]);
                self.push(MInst::Setcc { cc, dst });
            }
            InstData::Select {
                cond,
                if_true,
                if_false,
            } => {
                let dst = self.vreg(res[0]);
                if let Some((n, nan)) = crate::opt::usual_nan(f, res[0]) {
                    let src = self.use_val(n);
                    self.push(MInst::UsualNan { dst, src, nan });
                    return Ok(());
                }
                let float = self.ty(res[0]).is_float();
                let src = self.use_val(*if_true);
                self.copy_into(dst, *if_false);
                let cc = self.cond(*cond);
                self.push(if float {
                    MInst::XmmCmov {
                        cc,
                        double: true,
                        dst,
                        src,
                    }
                } else {
                    MInst::Cmov {
                        cc,
                        size: Size::S64,
                        dst,
                        src,
                    }
                });
            }
            InstData::Convert { op, to, arg } => self.convert(*op, *to, *arg, res[0])?,
            InstData::Load { kind, addr, offset } => {
                let addr = self.amode(*addr, *offset);
                let dst = self.vreg(res[0]);
                let kind = match kind {
                    MemKind::I32 | MemKind::I64U32 => LoadKind::Plain(Size::S32),
                    MemKind::I64 => LoadKind::Plain(Size::S64),
                    MemKind::F32 => LoadKind::F32,
                    MemKind::F64 => LoadKind::F64,
                    MemKind::V128 => LoadKind::V128,
                    MemKind::I32S8 => LoadKind::Ext(Ext::S {
                        from: 8,
                        to: Size::S32,
                    }),
                    MemKind::I32S16 => LoadKind::Ext(Ext::S {
                        from: 16,
                        to: Size::S32,
                    }),
                    MemKind::I64S8 => LoadKind::Ext(Ext::S {
                        from: 8,
                        to: Size::S64,
                    }),
                    MemKind::I64S16 => LoadKind::Ext(Ext::S {
                        from: 16,
                        to: Size::S64,
                    }),
                    MemKind::I64S32 => LoadKind::Ext(Ext::S {
                        from: 32,
                        to: Size::S64,
                    }),
                    MemKind::I32U8 | MemKind::I64U8 => LoadKind::Ext(Ext::Z { from: 8 }),
                    MemKind::I32U16 | MemKind::I64U16 => LoadKind::Ext(Ext::Z { from: 16 }),
                };
                self.push(MInst::Load { kind, dst, addr });
            }
            InstData::Store {
                kind,
                addr,
                value,
                offset,
            } => {
                if let Some(Change { op, size, by, least }) = self.changes.remove(&i) {
                    let addr = self.amode(*addr, *offset);
                    let src = match by {
                        Some(y) => self.reg_imm(y, size),
                        None => RegImm::Imm(0),
                    };
                    if let Some(least) = least {
                        let b = self.reg_imm(least, size);
                        self.push(MInst::CmpMem { bytes: if size == Size::S64 { 8 } else { 4 }, addr: addr.clone(), b });
                    }
                    self.push(MInst::AluToMem { op, size, addr, src });
                    return Ok(());
                }
                let word = f.resolve(*value);
                if let Some((n, nan)) = crate::opt::usual_nan(f, word).filter(|_| self.sunk[word.index()]) {
                    let src = self.use_val(n);
                    let addr = self.amode(*addr, *offset);
                    self.push(MInst::StoreUsualNan { src, addr, nan });
                    return Ok(());
                }
                let kind = match kind {
                    MemKind::I32 | MemKind::I64S32 | MemKind::I64U32 => StoreKind::B32,
                    MemKind::I64 => StoreKind::B64,
                    MemKind::F32 => StoreKind::F32,
                    MemKind::F64 => StoreKind::F64,
                    MemKind::V128 => StoreKind::V128,
                    MemKind::I32S8 | MemKind::I32U8 | MemKind::I64S8 | MemKind::I64U8 => {
                        StoreKind::B8
                    }
                    MemKind::I32S16 | MemKind::I32U16 | MemKind::I64S16 | MemKind::I64U16 => {
                        StoreKind::B16
                    }
                };
                // A constant that an immediate holds. (Of 16 bits those are slow to decode.)
                let bits = crate::opt::const_of(f, *value);
                let imm = bits.and_then(|bits| match kind {
                    StoreKind::B8 | StoreKind::B32 | StoreKind::F32 => Some((bits as i32, kind)),
                    StoreKind::B64 | StoreKind::F64 => i32::try_from(bits as i64).ok().map(|i| (i, StoreKind::B64)),
                    StoreKind::B16 | StoreKind::V128 => None,
                });
                if let Some((imm, kind)) = imm {
                    let addr = self.amode(*addr, *offset);
                    self.push(MInst::StoreImm { kind, imm, addr });
                    return Ok(());
                }
                let src = self.use_val(*value);
                let addr = self.amode(*addr, *offset);
                self.push(MInst::Store { kind, src, addr });
            }
            InstData::Call { func, args } => {
                let ext = &f.funcs[func.index()];
                let sig = f.sigs[ext.sig.index()].clone();
                if let Some(expected) = crate::atomics::signature(ext.id) {
                    if sig != expected {
                        return Err("x64: invalid atomic intrinsic signature".into());
                    }
                    let addr = self.use_val(args[0]);
                    let dst = self.vreg(res[0]);
                    if ext.id == crate::atomics::ADD32 {
                        self.copy_into(dst, args[1]);
                        self.push(MInst::AtomicAdd { addr, dst });
                    } else {
                        let expected = self.use_val(args[1]);
                        let replacement = self.use_val(args[2]);
                        self.push(MInst::AtomicCas {
                            addr,
                            expected,
                            replacement,
                            dst,
                        });
                    }
                } else {
                    self.call(&sig, CallTarget::Func(ext.id), args, res)?;
                }
            }
            InstData::CallIndirect { sig, callee, args } => {
                let sig = f.sigs[sig.index()].clone();
                let c = self.use_val(*callee);
                self.call(&sig, CallTarget::Reg(c), args, res)?;
            }
            InstData::Trap { code } => {
                self.has_traps = true;
                self.push(MInst::Trap { code: *code });
            }
            InstData::TrapIf { cond, code } => {
                self.has_traps = true;
                let cc = self.cond(*cond);
                self.push(MInst::TrapIf { cc, code: *code });
            }
            InstData::Jump { dest } => {
                let args = dest.args.iter().map(|&a| self.use_val(a)).collect();
                self.push(MInst::Jmp {
                    target: self.bmap[dest.block.index()],
                    args,
                });
            }
            InstData::Brif { cond, then, else_, .. } => {
                if !then.args.is_empty() || !else_.args.is_empty() {
                    return Err("x64: brif with arguments (critical edges not split)".into());
                }
                let (taken, not_taken) = (self.bmap[then.block.index()], self.bmap[else_.block.index()]);
                let mut cond = *cond;
                if let Some(to) = self.settled.get(&cond) {
                    self.push(MInst::Jmp { target: self.bmap[to.index()], args: Vec::new() });
                    return Ok(());
                }
                let mut pair = self.pairs.get(&cond).copied();
                if let Some(Chain { all, mut tests }) = self.chains.remove(&cond) {
                    let numbers: Vec<(usize, Value)> = tests.iter().enumerate().filter_map(|(k, &t)| Some((k, told_number(self.f, t, &self.sunk)?))).collect();
                    if let (true, &[(k, x), (m, y), ..]) = (all, &numbers[..]) {
                        if self.ty(x) == self.ty(y) {
                            tests.remove(m);
                            tests.remove(k);
                            pair = Some(compared_order(self.f, (x, y), then.block));
                        }
                    }
                    if pair.is_none() {
                        cond = tests.pop().expect("a chain has conditions");
                    }
                    for x in tests {
                        let cc = self.cond(x);
                        self.push(if all {
                            MInst::JccTo { cc: cc.invert(), target: not_taken }
                        } else {
                            MInst::JccTo { cc, target: taken }
                        });
                    }
                }
                let cc = match pair {
                    Some((x, y)) => {
                        let (a, b) = (self.use_val(x), self.use_val(y));
                        self.push(MInst::Ucomis { double: self.ty(x) == Type::F64, a, b });
                        CC::NP
                    }
                    None => self.cond(cond),
                };
                self.push(MInst::Jcc {
                    cc,
                    taken,
                    not_taken,
                });
            }
            InstData::BrTable {
                index,
                targets,
                default,
            } => {
                if targets.iter().chain([default]).any(|t| !t.args.is_empty()) {
                    return Err("x64: br_table with arguments (critical edges not split)".into());
                }
                let index = self.use_val(*index);
                self.push(MInst::BrTable {
                    index,
                    targets: targets.iter().map(|t| self.bmap[t.block.index()]).collect(),
                    default: self.bmap[default.block.index()],
                });
            }
            InstData::Return { args } => {
                let vals = args
                    .iter()
                    .map(|&a| {
                        let r = ret_reg(self.ty(a));
                        (self.use_val(a), r)
                    })
                    .collect();
                self.push(MInst::Ret { vals });
            }
        }
        Ok(())
    }

    fn packed(&mut self, opcode: u16, imm: Option<u8>, dst: VReg, src: VReg) {
        self.push(MInst::Packed {
            opcode,
            imm,
            dst,
            src,
        });
    }

    fn vector_copy(&mut self, src: VReg) -> VReg {
        let dst = self.fresh(Type::V128);
        self.push(MInst::XmmMov {
            double: true,
            dst,
            src,
        });
        dst
    }

    fn vector_select(&mut self, mask: VReg, yes: VReg, no: VReg) -> VReg {
        let dst = self.vector_copy(mask);
        self.packed(0xdb, None, dst, yes); // PAND
        let other = self.vector_copy(mask);
        self.packed(0xdf, None, other, no); // PANDN
        self.packed(0xeb, None, dst, other);
        dst
    }

    fn vector(&mut self, op: VectorOp, a: Value, b: Value, result: Value) {
        use VectorOp::*;
        let (a, b) = (self.use_val(a), self.use_val(b));
        let dst = self.vreg(result);
        let mut value = self.vector_copy(a);
        match op {
            I32x4Add => self.packed(0xfe, None, value, b),
            I32x4Eq => self.packed(0x76, None, value, b),
            I32x4Lt => {
                value = self.vector_copy(b);
                self.packed(0x66, None, value, a); // PCMPGTD
            }
            I32x4Mul if self.feat.sse41 => self.packed(0x3840, None, value, b),
            I32x4Mul => {
                // SSE2 multiplies the even unsigned lanes; low products are identical
                // for signed lanes. Shuffle odd lanes into that position and interleave.
                let odd_a = self.vector_copy(a);
                let odd_b = self.vector_copy(b);
                self.packed(0x70, Some(0xf5), odd_a, a);
                self.packed(0x70, Some(0xf5), odd_b, b);
                self.packed(0xf4, None, value, b);
                self.packed(0xf4, None, odd_a, odd_b);
                self.packed(0x70, Some(0x88), value, value);
                self.packed(0x70, Some(0x88), odd_a, odd_a);
                self.packed(0x62, None, value, odd_a); // PUNPCKLDQ
            }
            I32x4Min | I32x4Max if self.feat.sse41 => {
                self.packed(if op == I32x4Min { 0x3839 } else { 0x383d }, None, value, b)
            }
            I32x4Min | I32x4Max => {
                let mask = self.vector_copy(a);
                self.packed(0x66, None, mask, b);
                value = if op == I32x4Min {
                    self.vector_select(mask, b, a)
                } else {
                    self.vector_select(mask, a, b)
                };
            }
            F64x2Add => self.packed(0x58, None, value, b),
            F64x2Mul => self.packed(0x59, None, value, b),
            F64x2Eq => self.packed(0xc2, Some(0), value, b),
            F64x2Lt => self.packed(0xc2, Some(1), value, b),
            F64x2Sub => self.packed(0x5c, None, value, b),
            F64x2Div => self.packed(0x5e, None, value, b),
            F32x4Add => self.packed(PACKED_PS | 0x58, None, value, b),
            F32x4Sub => self.packed(PACKED_PS | 0x5c, None, value, b),
            F32x4Mul => self.packed(PACKED_PS | 0x59, None, value, b),
            F32x4Div => self.packed(PACKED_PS | 0x5e, None, value, b),
            F32x4Eq => self.packed(PACKED_PS | 0xc2, Some(0), value, b),
            F32x4Lt => self.packed(PACKED_PS | 0xc2, Some(1), value, b),
            I32x4Sub => self.packed(0xfa, None, value, b),
            F64x2Min | F64x2Max | F32x4Min | F32x4Max => {
                // MINPD/MAXPD do not implement the IR's NaN and signed-zero rules.
                let ps = if matches!(op, F32x4Min | F32x4Max) { PACKED_PS } else { 0 };
                let min = matches!(op, F64x2Min | F32x4Min);
                let less = self.vector_copy(a);
                self.packed(ps | 0xc2, Some(1), less, b);
                value = if min {
                    self.vector_select(less, a, b)
                } else {
                    self.vector_select(less, b, a)
                };
                let equal = self.vector_copy(a);
                self.packed(ps | 0xc2, Some(0), equal, b);
                let zeros = self.vector_copy(a);
                self.packed(if min { 0xeb } else { 0xdb }, None, zeros, b);
                value = self.vector_select(equal, zeros, value);
                let unordered = self.vector_copy(a);
                self.packed(ps | 0xc2, Some(3), unordered, b);
                let sum = self.vector_copy(a);
                self.packed(ps | 0x58, None, sum, b);
                value = self.vector_select(unordered, sum, value);
            }
            And => self.packed(0xdb, None, value, b),
            Or => self.packed(0xeb, None, value, b),
            Xor => self.packed(0xef, None, value, b),
            AndNot => {
                value = self.vector_copy(b);
                self.packed(0xdf, None, value, a);
            }
        }
        self.push(MInst::XmmMov {
            double: true,
            dst,
            src: value,
        });
    }

    fn unary(&mut self, op: UnaryOp, arg: Value, r: Value) -> Result<(), String> {
        let ty = self.ty(arg);
        let size = size_of(ty);
        let double = ty == Type::F64;
        let dst = self.vreg(r);
        match op {
            UnaryOp::Clz | UnaryOp::Ctz | UnaryOp::Popcnt => {
                let bop = match op {
                    UnaryOp::Clz if self.feat.lzcnt => BitOp::Lzcnt,
                    UnaryOp::Clz => BitOp::ClzBsr,
                    UnaryOp::Ctz if self.feat.bmi1 => BitOp::Tzcnt,
                    UnaryOp::Ctz => BitOp::CtzBsf,
                    _ if self.feat.popcnt => BitOp::Popcnt,
                    _ => return Err("x64: popcnt needs the POPCNT extension".into()),
                };
                let src = self.use_val(arg);
                self.push(MInst::Bit {
                    op: bop,
                    size,
                    dst,
                    src,
                });
            }
            UnaryOp::Sext8 | UnaryOp::Sext16 | UnaryOp::Sext32 => {
                let from = match op {
                    UnaryOp::Sext8 => 8,
                    UnaryOp::Sext16 => 16,
                    _ => 32,
                };
                let src = self.use_val(arg);
                self.push(MInst::MovX {
                    ext: Ext::S { from, to: size },
                    dst,
                    src,
                });
            }
            UnaryOp::Fneg | UnaryOp::Fabs => {
                let sign = if double {
                    1u64 << 63
                } else {
                    0x8000_0000_8000_0000
                };
                let (op, mask) = if op == UnaryOp::Fneg {
                    (MaskOp::Xor, sign)
                } else {
                    (MaskOp::And, !sign)
                };
                self.copy_into(dst, arg);
                self.push(MInst::XmmMask {
                    op,
                    double,
                    dst,
                    mask,
                });
            }
            UnaryOp::Sqrt => {
                let src = self.use_val(arg);
                self.push(MInst::XmmSqrt { double, dst, src });
            }
            UnaryOp::Ceil | UnaryOp::Floor | UnaryOp::Trunc | UnaryOp::Nearest => {
                if !self.feat.sse41 {
                    return Err("x64: float rounding needs SSE4.1".into());
                }
                // Rounding-control immediates, with bit 3 suppressing the precision exception.
                let mode = match op {
                    UnaryOp::Nearest => 8,
                    UnaryOp::Floor => 9,
                    UnaryOp::Ceil => 10,
                    _ => 11,
                };
                let src = self.use_val(arg);
                self.push(MInst::XmmRound {
                    double,
                    mode,
                    dst,
                    src,
                });
            }
            UnaryOp::Eqz => return Err("x64: eqz reached lowering".into()),
        }
        Ok(())
    }

    fn binary(&mut self, op: BinaryOp, a: Value, b: Value, r: Value) -> Result<(), String> {
        use BinaryOp::*;
        let ty = self.ty(a);
        let size = size_of(ty);
        let double = ty == Type::F64;
        let dst = self.vreg(r);
        if let Some(&(base, index, scale)) = self.scaled.get(&r) {
            let addr = Amode { base: self.use_val(base), index: Some(self.use_val(index)), scale, disp: 0 };
            self.push(MInst::Lea { size, dst, addr });
            return Ok(());
        }
        if let (Iadd, ValueDef::Result(at, 0)) = (op, self.f.values[r.index()].def) {
            if let Some((c, x)) = carried(self.f, at).filter(|&(c, _)| self.sunk[self.f.results(c)[0].index()]) {
                let InstData::IntCmp { args: [_, most], .. } = *self.f.inst(c) else { unreachable!() };
                self.copy_into(dst, x);
                let b = self.reg_imm(most, size);
                self.push(MInst::Cmp { size, a: dst, b });
                self.push(MInst::Alu { op: AluOp::Adc, size, dst, src: RegImm::Imm(0) });
                return Ok(());
            }
        }
        for (x, y) in [(a, b), (b, a)] {
            let Some((_, addr)) = self.loaded(y) else { continue };
            self.copy_into(dst, x);
            let alu = match op {
                Iadd => AluOp::Add,
                Isub => AluOp::Sub,
                Band => AluOp::And,
                Bor => AluOp::Or,
                Bxor => AluOp::Xor,
                _ => {
                    let op = match op {
                        Fadd => XmmOp::Add,
                        Fsub => XmmOp::Sub,
                        Fmul => XmmOp::Mul,
                        _ => XmmOp::Div,
                    };
                    self.push(MInst::XmmAluMem { op, double, dst, addr });
                    return Ok(());
                }
            };
            self.push(MInst::AluMem { op: alu, size, dst, addr });
            return Ok(());
        }
        // `dst = a + b` / `a ± imm` as one three-operand `lea`: no copy of `a` when it stays
        // live, and no read-modify-write of a spilled destination.
        if matches!(op, Iadd | Isub) && ty.is_int() {
            let (x, y) = if self.iconst(a).is_some() && op == Iadd { (b, a) } else { (a, b) };
            let disp = match (op, self.imm(y, size)) {
                (Iadd, Some(i)) => Some(Some(i)),
                (Isub, Some(i)) if i != i32::MIN => Some(Some(-i)),
                (Iadd, None) if self.iconst(y).is_none() && self.iconst(x).is_none() => Some(None),
                _ => None,
            };
            if let (Some(disp), None) = (disp, self.iconst(x)) {
                let base = self.use_val(x);
                let (index, disp) = match disp {
                    Some(d) => (None, d),
                    None => (Some(self.use_val(y)), 0),
                };
                self.push(MInst::Lea {
                    size,
                    dst,
                    addr: Amode {
                        base,
                        index,
                        scale: 0,
                        disp,
                    },
                });
                return Ok(());
            }
        }
        match op {
            Iadd | Isub | Band | Bor | Bxor => {
                let (a, b) =
                    if op != Isub && self.imm(b, size).is_none() && self.imm(a, size).is_some() {
                        (b, a)
                    } else {
                        (a, b)
                    };
                let aop = match op {
                    Iadd => AluOp::Add,
                    Isub => AluOp::Sub,
                    Band => AluOp::And,
                    Bor => AluOp::Or,
                    _ => AluOp::Xor,
                };
                if let (Band, Some(mask @ (0xff | 0xffff)), None) = (op, self.imm(b, size), self.iconst(a)) {
                    let src = self.use_val(a);
                    self.push(MInst::MovX { ext: Ext::Z { from: if mask == 0xff { 8 } else { 16 } }, dst, src });
                    return Ok(());
                }
                let src = self.reg_imm(b, size);
                self.copy_into(dst, a);
                self.push(MInst::Alu {
                    op: aop,
                    size,
                    dst,
                    src,
                });
            }
            Imul => {
                if let Some(imm) = self.imm(b, size) {
                    let src = self.use_val(a);
                    self.push(MInst::Imul3 {
                        size,
                        dst,
                        src,
                        imm,
                    });
                } else if let Some(imm) = self.imm(a, size) {
                    let src = self.use_val(b);
                    self.push(MInst::Imul3 {
                        size,
                        dst,
                        src,
                        imm,
                    });
                } else {
                    let src = self.use_val(b);
                    self.copy_into(dst, a);
                    self.push(MInst::Imul { size, dst, src });
                }
            }
            Sdiv | Srem if self.sdiv_const(op == Srem, size, a, b, dst) => {}
            Sdiv | Udiv | Srem | Urem => {
                let dividend = self.use_val(a);
                let divisor = self.use_val(b);
                self.push(MInst::Div {
                    signed: matches!(op, Sdiv | Srem),
                    size,
                    rem: matches!(op, Srem | Urem),
                    dividend,
                    divisor,
                    dst,
                });
            }
            Ishl | Ushr | Sshr | Rotl | Rotr => {
                let sop = match op {
                    Ishl => ShiftOp::Shl,
                    Ushr => ShiftOp::Shr,
                    Sshr => ShiftOp::Sar,
                    Rotl => ShiftOp::Rol,
                    _ => ShiftOp::Ror,
                };
                if let Some(c) = self.iconst(b) {
                    let amt = (c & (ty.bits() as u64 - 1)) as u8;
                    if amt == 0 && size == Size::S32 && self.iconst(a).is_none() {
                        let src = self.use_val(a);
                        self.push(MInst::Mov { size, dst, src });
                        return Ok(());
                    }
                    self.copy_into(dst, a);
                    if amt != 0 {
                        self.push(MInst::ShiftImm {
                            op: sop,
                            size,
                            dst,
                            amt,
                        });
                    }
                } else if self.feat.bmi2 && matches!(op, Ishl | Ushr | Sshr) {
                    let src = self.use_val(a);
                    let amt = self.use_val(b);
                    self.push(MInst::ShiftX {
                        op: sop,
                        size,
                        dst,
                        src,
                        amt,
                    });
                } else {
                    let amt = self.use_val(b);
                    self.copy_into(dst, a);
                    self.push(MInst::ShiftCl {
                        op: sop,
                        size,
                        dst,
                        amt,
                    });
                }
            }
            Fadd | Fsub | Fmul | Fdiv => {
                let xop = match op {
                    Fadd => XmmOp::Add,
                    Fsub => XmmOp::Sub,
                    Fmul => XmmOp::Mul,
                    _ => XmmOp::Div,
                };
                let fconst = |l: &Self, v: Value| match l.def(v) {
                    Some(InstData::F64const { bits }) => Some(*bits),
                    Some(InstData::F32const { bits }) => Some(*bits as u64),
                    _ => None,
                };
                // A constant operand is read from the pool by the instruction itself.
                let nan = |bits: u64| {
                    if double {
                        f64::from_bits(bits).is_nan()
                    } else {
                        f32::from_bits(bits as u32).is_nan()
                    }
                };
                // (Swapping keeps the result except for which NaN payload wins.)
                let (a, b) = if matches!(op, Fadd | Fmul)
                    && fconst(self, b).is_none()
                    && fconst(self, a).is_some_and(|k| !nan(k))
                {
                    (b, a)
                } else {
                    (a, b)
                };
                if let (Some(bits), None) = (fconst(self, b), fconst(self, a)) {
                    self.copy_into(dst, a);
                    self.push(MInst::XmmAluConst {
                        op: xop,
                        double,
                        dst,
                        bits,
                    });
                    return Ok(());
                }
                let src = self.use_val(b);
                self.copy_into(dst, a);
                self.push(MInst::XmmAlu {
                    op: xop,
                    double,
                    dst,
                    src,
                });
            }
            Fmin | Fmax => {
                let src = self.use_val(b);
                self.copy_into(dst, a);
                self.push(MInst::XmmMinMax {
                    min: op == Fmin,
                    double,
                    dst,
                    src,
                });
            }
            Fcopysign => return Err("x64: fcopysign reached lowering".into()),
        }
        Ok(())
    }

    fn convert(&mut self, op: ConvOp, to: Type, arg: Value, r: Value) -> Result<(), String> {
        let from = self.ty(arg);
        if op == ConvOp::Uext || self.alias[r.index()] != r {
            return Ok(());
        }
        let dst = self.vreg(r);
        if let Some((bytes, addr)) = self.loaded(arg) {
            self.push(match op {
                ConvOp::Sext => MInst::Load { kind: LoadKind::Ext(Ext::S { from: 32, to: Size::S64 }), dst, addr },
                _ => MInst::CvtMemToFloat { src_size: if bytes == 8 { Size::S64 } else { Size::S32 }, double: to == Type::F64, dst, addr },
            });
            return Ok(());
        }
        match op {
            ConvOp::Wrap => {
                if let Some(c) = self.iconst(arg) {
                    self.push(MInst::MovImm {
                        size: Size::S32,
                        dst,
                        imm: c as u32 as u64,
                    });
                } else {
                    let src = self.use_val(arg);
                    self.push(MInst::Mov {
                        size: Size::S32,
                        dst,
                        src,
                    });
                }
            }
            ConvOp::Sext => {
                let src = self.use_val(arg);
                self.push(MInst::MovX {
                    ext: Ext::S {
                        from: 32,
                        to: Size::S64,
                    },
                    dst,
                    src,
                });
            }
            ConvOp::FromSint => {
                let src = self.use_val(arg);
                self.push(MInst::CvtIntToFloat {
                    src_size: size_of(from),
                    double: to == Type::F64,
                    dst,
                    src,
                });
            }
            // Out of range or for NaN the hardware gives the least integer.
            ConvOp::ToSint | ConvOp::ToSintAny | ConvOp::ToSintWhole => {
                let src = self.use_val(arg);
                self.push(MInst::CvtFloatToInt {
                    dst_size: size_of(to),
                    double: from == Type::F64,
                    dst,
                    src,
                });
            }
            ConvOp::Promote | ConvOp::Demote => {
                let src = self.use_val(arg);
                self.push(MInst::CvtFloatFloat {
                    to_double: op == ConvOp::Promote,
                    dst,
                    src,
                });
            }
            ConvOp::Bitcast => {
                let src = self.use_val(arg);
                let size = size_of(to);
                self.push(if to.is_float() {
                    MInst::GprToXmm { size, dst, src }
                } else {
                    MInst::XmmToGpr { size, dst, src }
                });
            }
            ConvOp::Uext
            | ConvOp::FromUint
            | ConvOp::ToUint
            | ConvOp::ToInt32Modulo
            | ConvOp::ToSintSat
            | ConvOp::ToUintSat => return Err(format!("x64: {op:?} reached lowering")),
        }
        Ok(())
    }
}
