//! IR → x64 [`MInst`]s over virtual registers.
//!
//! Instruction selection follows RyuJIT's containment (docs/jit-notes/lowering-emit.md):
//! - integer constants that fit an `imm32` become immediates of their user (commutative
//!   operands are swapped to get there); constants needed in a register are rematerialized at
//!   each use, so they never hold a register across a loop;
//! - a compare whose only use is a `brif`/`select`/`trap_if` in the same block is emitted right
//!   before it and feeds `jcc`/`cmov` directly from the flags;
//! - an `iadd` whose only use is a load or store address folds into the address mode;
//! - `uext` is free: I32 values are always kept zero-extended in their 64-bit register.

use super::inst::*;
use super::regs::*;
use super::Features;
use crate::cfg::Cfg;
use crate::eval;
use crate::ir::*;
use crate::machinst::*;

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

struct Lower<'a> {
    f: &'a Function,
    abi: &'a Abi,
    feat: &'a Features,
    vc: VCode<MInst>,
    vregs: Vec<Option<VReg>>,
    /// `uext` results map to their operand.
    alias: Vec<Value>,
    /// Instructions emitted at their single user instead of at their definition.
    sunk: Vec<bool>,
    /// The conditions of the branches on several, by what they are combined in.
    chains: std::collections::HashMap<Value, Chain>,
    bmap: Vec<usize>,
    outgoing: u32,
    has_traps: bool,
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
    let nv = f.values.len();
    let mut alias: Vec<Value> = (0..nv as u32).map(Value).collect();
    let mut uses = vec![0u32; nv];
    let mut user: Vec<Option<Inst>> = vec![None; nv];
    let mut inst_block: Vec<Option<Block>> = vec![None; f.insts.len()];
    for &b in &cfg.rpo {
        for &i in &f.blocks[b.index()].insts {
            inst_block[i.index()] = Some(b);
            f.inst(i).for_each_arg(|a| {
                uses[a.index()] += 1;
                user[a.index()] = Some(i);
            });
            if let InstData::Convert { op, arg, .. } = *f.inst(i) {
                if op == ConvOp::Uext || op == ConvOp::Sext && natural(f, arg) {
                    let r = f.results(i)[0];
                    alias[r.index()] = alias[arg.index()];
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
    for &b in &cfg.rpo {
        for &i in &f.blocks[b.index()].insts {
            let [r] = f.results(i) else { continue };
            let Some(u) = user[r.index()] else { continue };
            if uses[r.index()] != 1 || inst_block[u.index()] != Some(b) {
                continue;
            }
            let ok = match f.inst(i) {
                InstData::IntCmp { .. } | InstData::FloatCmp { .. } => matches!(f.inst(u),
                    InstData::Brif { cond, .. } | InstData::Select { cond, .. }
                        | InstData::TrapIf { cond, .. } if cond == r),
                // One load extends the number it reads.
                InstData::Load { kind: MemKind::I32, .. } => {
                    matches!(f.inst(u), InstData::Convert { op: ConvOp::Sext, .. })
                        && f.blocks[b.index()]
                            .insts
                            .iter()
                            .skip_while(|&&at| at != i)
                            .skip(1)
                            .take_while(|&&at| at != u)
                            .all(|&at| f.inst(at).is_pure())
                }
                _ => false,
            };
            sunk[r.index()] = ok;
        }
    }
    fold_addresses(f, cfg, &uses, &mut sunk);
    // A branch on `a | b` or `a & b` with compares tests and branches for each instead of
    // materializing them (see the `Brif` lowering).
    let mut chains = std::collections::HashMap::new();
    for &b in &cfg.rpo {
        let Some(t) = f.terminator(b) else { continue };
        let InstData::Brif { cond, .. } = *f.inst(t) else { continue };
        if let Some((chain, gone)) = conditions(f, cond, &uses, &inst_block, b) {
            for v in gone {
                sunk[v.index()] = true;
            }
            chains.insert(cond, chain);
        } else if let ValueDef::Result(i, 0) = f.values[cond.index()].def {
            let band = matches!(f.inst(i), InstData::Binary { op: BinaryOp::Band, .. });
            sunk[cond.index()] |= band && uses[cond.index()] == 1 && inst_block[i.index()] == Some(b);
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
            } else if let Some(band) = masked(f, i).filter(|m| {
                uses[m.index()] == 1 && matches!(f.values[m.index()].def, ValueDef::Result(at, 0) if inst_block[at.index()] == Some(b))
            }) {
                sunk[band.index()] = true;
            }
        }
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
    fold_loads(f, cfg, &uses, &user, &inst_block, &mut sunk);
    fold_tops(f, cfg, &uses, &mut sunk);

    let entry = f.entry();
    let pre_entry = !cfg.preds[entry.index()].is_empty();
    let (order, mut cold) = crate::cfg::native_layout(f, cfg);
    // Cold calls can save live caller-saved registers, except for vectors
    // which would need wider save slots.
    if f.values.iter().any(|v| v.ty == Type::V128) {
        cold.fill(false);
    }
    let mut bmap = vec![usize::MAX; f.blocks.len()];
    for (i, &b) in order.iter().enumerate() {
        bmap[b.index()] = i + pre_entry as usize;
    }

    let mut l = Lower {
        f,
        abi,
        feat,
        // About one and a half machine instructions per IR instruction.
        vc: VCode::with_capacity(f.insts.len() + f.insts.len() / 2 + 16),
        vregs: vec![None; nv],
        alias,
        sunk,
        chains,
        bmap,
        outgoing: 0,
        has_traps: false,
    };

    if pre_entry {
        let params: Vec<VReg> = f.blocks[entry.index()]
            .params
            .iter()
            .map(|&p| l.vc.new_vreg(class_of(f.value_type(p))))
            .collect();
        l.args(&params);
        let args = params.clone();
        l.vc.insts.push(MInst::Jmp { target: 1, args });
        l.vc.blocks.push(VBlock {
            params: Vec::new(),
            start: 0,
            end: l.vc.insts.len(),
            succs: vec![1],
            loop_depth: 0,
            cold: false,
        });
    }

    for &b in &order {
        let start = l.vc.insts.len();
        let bparams: Vec<Value> = f.blocks[b.index()].params.clone();
        let params = if b == entry && !pre_entry {
            let targets: Vec<VReg> = bparams.iter().map(|&p| l.vreg(p)).collect();
            l.args(&targets);
            Vec::new()
        } else {
            bparams.iter().map(|&p| l.vreg(p)).collect()
        };
        for &i in &f.blocks[b.index()].insts {
            l.inst(i)?;
        }
        let succs = f.successors(b).map(|s| l.bmap[s.index()]).collect();
        l.vc.blocks.push(VBlock {
            params,
            start,
            end: l.vc.insts.len(),
            succs,
            loop_depth: cfg.loop_depth[b.index()],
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

/// What a compare `cc` of a loaded `kind` with `b` is in memory: of one byte, or of all of it.
fn compares_loaded(f: &Function, kind: MemKind, cc: IntCC, b: Value) -> Option<bool> {
    let known = constant(f, b);
    match kind {
        MemKind::I32 => Some(false),
        MemKind::I64 => known.is_none_or(|n| i32::try_from(n).is_ok()).then_some(false),
        // The upper bits are zero: as many bits compare the same when both are taken without a sign.
        MemKind::I32U8 | MemKind::I64U8 => {
            let same = !matches!(cc, IntCC::Slt | IntCC::Sge) || known != Some(0);
            known.is_some_and(|n| (0..256).contains(&n) && same).then_some(true)
        }
        _ => None,
    }
}

/// Mark the loads for one compare that can be done with what is in memory.
fn fold_loads(f: &Function, cfg: &Cfg, uses: &[u32], user: &[Option<Inst>], inst_block: &[Option<Block>], sunk: &mut [bool]) {
    for &b in &cfg.rpo {
        let insts = &f.blocks[b.index()].insts;
        // What nothing after it in the block changes, from the end on.
        for &i in insts.iter().rev() {
            match f.inst(i) {
                InstData::Load { kind, .. } => {
                    let r = f.results(i)[0];
                    let once = |v: Value| if uses[v.index()] == 1 { user[v.index()].filter(|u| inst_block[u.index()] == Some(b)) } else { None };
                    let Some(at) = once(r) else { continue };
                    if sunk[r.index()] {
                        continue;
                    }
                    let folds = match *f.inst(at) {
                        InstData::IntCmp { cc, args: [x, y] } => {
                            x == r && y != r && !(constant(f, y).is_none() && sunk[y.index()]) && compares_loaded(f, *kind, cc, y).is_some()
                        }
                        InstData::Binary { op: BinaryOp::Band, .. } => {
                            let band = f.results(at)[0];
                            let masks = mask_of(f, at).is_some_and(|(x, _, mask)| x == r && (*kind == MemKind::I32 || mask as u32 <= 255));
                            let test = once(band).filter(|&u| masked(f, u) == Some(band) && sunk[band.index()]);
                            masks && matches!(kind, MemKind::I32 | MemKind::I32U8) && test.is_some()
                        }
                        _ => false,
                    };
                    sunk[r.index()] = folds;
                }
                i if i.is_pure() || i.is_terminator() || matches!(i, InstData::Prefetch { .. }) => {}
                _ => break,
            }
        }
    }
}

/// Mark the shifts for nothing but compares that `Lower::int_cmp` does without (see [`Function::top`]).
fn fold_tops(f: &Function, cfg: &Cfg, uses: &[u32], sunk: &mut [bool]) {
    let Some((_, top)) = f.top else { return };
    let mut without = vec![0u32; f.values.len()];
    for &b in &cfg.rpo {
        for &i in &f.blocks[b.index()].insts {
            if let InstData::IntCmp { cc: IntCC::Eq | IntCC::Ne, args: [x, y] } = *f.inst(i) {
                if constant(f, y) == Some(top as i64) && topped(f, x).is_some() {
                    without[x.index()] += 1;
                }
            }
        }
    }
    for (v, n) in without.into_iter().enumerate().filter(|&(_, n)| n != 0) {
        sunk[v] |= n == uses[v];
    }
}

/// What `v` has the upper bits of that [`Function::top`] is about.
fn topped(f: &Function, v: Value) -> Option<Value> {
    let (by, _) = f.top?;
    let ValueDef::Result(i, 0) = f.values[v.index()].def else { return None };
    match *f.inst(i) {
        InstData::Binary { op: BinaryOp::Ushr, args: [w, n] } if constant(f, n) == Some(by.into()) => Some(w),
        _ => None,
    }
}

/// Whether the I32 `v` is never negative.
fn natural(f: &Function, v: Value) -> bool {
    let ValueDef::Result(i, 0) = f.values[v.index()].def else { return false };
    let small = |v: Value, most: i64| matches!(f.values[v.index()].def, ValueDef::Result(i, 0)
        if matches!(*f.inst(i), InstData::Iconst { imm, .. } if (1..=most).contains(&imm)));
    match *f.inst(i) {
        InstData::Load { kind: MemKind::I32U8 | MemKind::I32U16, .. } | InstData::IntCmp { .. } | InstData::FloatCmp { .. } => true,
        InstData::Binary { op: BinaryOp::Band, args: [x, y] } => small(x, i32::MAX.into()) || small(y, i32::MAX.into()),
        InstData::Binary { op: BinaryOp::Ushr, args: [_, by] } => small(by, 31),
        _ => false,
    }
}

/// `x + y` as a number and a constant that an address can have.
fn plus_constant(f: &Function, [x, y]: [Value; 2]) -> Option<(Value, i32)> {
    let known = |v: Value| match f.values[v.index()].def {
        ValueDef::Result(i, 0) => match *f.inst(i) {
            InstData::Iconst { imm, .. } => i32::try_from(imm).ok(),
            _ => None,
        },
        _ => None,
    };
    known(y).map(|n| (x, n)).or_else(|| known(x).map(|n| (y, n)))
}

/// `x + y` as a base and an index, with what the index is a multiple of when an address can scale it.
fn scaled_index(f: &Function, [x, y]: [Value; 2]) -> (Value, Value, Option<(Value, u8)>) {
    let scaled = |v: Value| match f.values[v.index()].def {
        ValueDef::Result(i, 0) => match *f.inst(i) {
            InstData::Binary { op: BinaryOp::Ishl, args: [of, by] } => match f.values[by.index()].def {
                ValueDef::Result(i, 0) => match *f.inst(i) {
                    InstData::Iconst { imm: imm @ 1..=3, .. } => Some((of, imm as u8)),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        },
        _ => None,
    };
    match (scaled(y), scaled(x)) {
        (None, by @ Some(_)) => (y, x, by),
        (by, _) => (x, y, by),
    }
}

/// Mark the sums and multiples that every use can have inside of its address (see `Lower::amode`)
/// as computed there.
fn fold_addresses(f: &Function, cfg: &Cfg, uses: &[u32], sunk: &mut [bool]) {
    /// How a value is used by addresses.
    #[derive(Clone, Copy, Default)]
    struct Within {
        /// As one or as the base of one, and as a scaled index.
        base: u32,
        index: u32,
        /// One of them has an index already.
        indexed: bool,
        /// The deepest loop with one, and how far from it they reach.
        depth: u32,
        reach: i64,
    }
    let mut within = vec![Within::default(); f.values.len()];
    let is_const = |v: Value| matches!(f.values[v.index()].def, ValueDef::Result(i, 0) if matches!(f.inst(i), InstData::Iconst { .. }));
    // Every use comes before what it uses.
    for &b in cfg.rpo.iter().rev() {
        let depth = cfg.loop_depth[b.index()];
        for &i in f.blocks[b.index()].insts.iter().rev() {
            let (op, args) = match *f.inst(i) {
                InstData::Load { addr, offset, .. } | InstData::Store { addr, offset, .. } | InstData::Prefetch { addr, offset } => {
                    let w = &mut within[addr.index()];
                    w.base += 1;
                    w.depth = w.depth.max(depth);
                    w.reach = w.reach.max(i64::from(offset).abs());
                    continue;
                }
                InstData::Binary { op: op @ (BinaryOp::Iadd | BinaryOp::Ishl), args } => (op, args),
                _ => continue,
            };
            let r = f.results(i)[0];
            let (w, count) = (within[r.index()], uses[r.index()]);
            if f.value_type(r) != Type::I64 || count == 0 {
                continue;
            }
            if op == BinaryOp::Ishl {
                sunk[r.index()] = w.index == count;
                continue;
            }
            let all = w.base == count;
            if let Some((x, n)) = plus_constant(f, args) {
                let reach = w.reach + i64::from(n).abs();
                if all && reach < i64::from(i32::MAX) {
                    sunk[r.index()] = true;
                    let x = &mut within[x.index()];
                    x.base += 1;
                    x.indexed |= w.indexed;
                    x.depth = x.depth.max(w.depth);
                    x.reach = x.reach.max(reach);
                }
                continue;
            }
            let (base, index, scaled) = scaled_index(f, args);
            let made = args.into_iter().any(is_const);
            // Two registers for one are no gain in a loop that it does not change in, and neither is a
            // constant made for each use.
            let folds = all && !w.indexed && w.depth <= depth && (count == 1 || !made);
            if scaled.is_some() && (folds || !made) {
                within[index.index()].index += 1;
            }
            if folds {
                sunk[r.index()] = true;
                let x = &mut within[base.index()];
                x.base += 1;
                x.indexed = true;
                x.depth = x.depth.max(w.depth);
                x.reach = x.reach.max(w.reach);
            }
        }
    }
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
            _ if op == BinaryOp::Bor || crate::opt::is_truth(f, v, 4) => tests.push(v),
            _ => return None,
        }
        if tests.len() + todo.len() > MOST {
            return None;
        }
    }
    (tests.len() > 1 && compares > 0).then_some((Chain { all: op == BinaryOp::Band, tests }, gone))
}

/// Conditions a branch takes when all or one of them holds.
struct Chain {
    all: bool,
    tests: Vec<Value>,
}

/// `x & mask` when `cmp` is a compare of just that with zero that a `test` can do.
fn masked(f: &Function, cmp: Inst) -> Option<Value> {
    let InstData::IntCmp { cc: IntCC::Eq | IntCC::Ne, args: [band, zero] } = *f.inst(cmp) else { return None };
    let ValueDef::Result(z, 0) = f.values[zero.index()].def else { return None };
    let ValueDef::Result(i, 0) = f.values[band.index()].def else { return None };
    (matches!(f.inst(z), InstData::Iconst { imm: 0, .. }) && mask_of(f, i).is_some()).then_some(band)
}

/// Of `x & mask`: `x`, and the mask when a `test` can have it.
fn mask_of(f: &Function, band: Inst) -> Option<(Value, Size, i32)> {
    let known = |v: Value| match f.values[v.index()].def {
        ValueDef::Result(i, 0) => match *f.inst(i) {
            InstData::Iconst { imm, .. } => Some(imm),
            _ => None,
        },
        _ => None,
    };
    let InstData::Binary { op: BinaryOp::Band, args: [l, r] } = *f.inst(band) else { return None };
    let (x, mask) = known(r).map(|m| (l, m)).or_else(|| known(l).map(|m| (r, m)))?;
    if f.value_type(x) == Type::I32 || u32::try_from(mask).is_ok() {
        return Some((x, Size::S32, mask as i32));
    }
    Some((x, Size::S64, i32::try_from(mask).ok()?))
}

/// Whether the upper half of the I64 `v` is zero.
fn upper_half_zero(f: &Function, v: Value) -> bool {
    let ValueDef::Result(i, 0) = f.values[v.index()].def else { return false };
    match *f.inst(i) {
        InstData::Load { kind: MemKind::I64U32 | MemKind::I64U16 | MemKind::I64U8, .. } | InstData::Convert { op: ConvOp::Uext, .. } => true,
        InstData::Binary { op: BinaryOp::Ushr, args: [_, by] } => {
            matches!(f.values[by.index()].def, ValueDef::Result(k, 0) if matches!(*f.inst(k), InstData::Iconst { imm: 32..=63, .. }))
        }
        _ => false,
    }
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
                let r = self.fresh(self.ty(self.alias[v.index()]));
                self.copy_into(r, v);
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
        let (locs, _) = arg_locs(self.abi, &tys);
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

    /// The condition `cc` of `a` and `b` as flags of a compare with what is in memory, when `a` is a load
    /// for this one ([`fold_loads`]).
    fn cmp_loaded(&mut self, cc: IntCC, a: Value, b: Value) -> Option<CC> {
        if !self.sunk[a.index()] {
            return None;
        }
        match self.def(a).cloned()? {
            InstData::Load { kind, addr, offset } => {
                let byte = compares_loaded(self.f, kind, cc, b)?;
                let size = if kind == MemKind::I64 { Size::S64 } else { Size::S32 };
                let b = match self.imm(b, size) {
                    Some(n) => RegImm::Imm(n),
                    None => RegImm::Reg(self.use_val(b)),
                };
                let addr = self.amode(addr, offset);
                self.push(MInst::CmpMem { size, byte, addr, b });
                Some(int_cc(match cc {
                    IntCC::Slt if byte => IntCC::Ult,
                    IntCC::Sle if byte => IntCC::Ule,
                    IntCC::Sgt if byte => IntCC::Ugt,
                    IntCC::Sge if byte => IntCC::Uge,
                    cc => cc,
                }))
            }
            InstData::Binary { op: BinaryOp::Band, .. } => {
                let ValueDef::Result(band, 0) = self.f.values[a.index()].def else { return None };
                let (x, _, imm) = mask_of(self.f, band)?;
                let Some(InstData::Load { kind, addr, offset }) = self.def(x).filter(|_| self.sunk[x.index()]).cloned() else { return None };
                let addr = self.amode(addr, offset);
                self.push(MInst::TestMem { byte: kind == MemKind::I32U8, addr, imm });
                Some(int_cc(cc))
            }
            _ => None,
        }
    }

    fn int_cmp(&mut self, cc: IntCC, a: Value, b: Value) -> CC {
        if let Some(flags) = self.cmp_loaded(cc, a, b) {
            return flags;
        }
        if let (IntCC::Eq | IntCC::Ne, Some((by, top)), Some(w)) = (cc, self.f.top, topped(self.f, a)) {
            if self.sunk[a.index()] && self.iconst(b) == Some(top) {
                let a = self.use_val(w);
                self.push(MInst::Cmp { size: Size::S64, a, b: RegImm::Wide(top << by) });
                return if cc == IntCC::Eq { CC::AE } else { CC::B };
            }
        }
        let size = size_of(self.ty(a));
        if size == Size::S64 && !self.sunk[a.index()] && upper_half_zero(self.f, a) {
            if let Some(c) = self.iconst(b).and_then(|c| u32::try_from(c).ok()).filter(|&c| c != 0) {
                let a = self.use_val(a);
                self.push(MInst::Cmp { size: Size::S32, a, b: RegImm::Imm(c as i32) });
                return int_cc(match cc {
                    IntCC::Slt => IntCC::Ult,
                    IntCC::Sle => IntCC::Ule,
                    IntCC::Sgt => IntCC::Ugt,
                    IntCC::Sge => IntCC::Uge,
                    cc => cc,
                });
            }
        }
        if self.sunk[a.index()] {
            // `((k >> s) & 1) cc 0`, with `a` and the shift sunk by `bit_test_parts`.
            if let Some(InstData::Binary { args: [l, r], .. }) = self.def(a).cloned() {
                let shift = if self.iconst(r) == Some(1) { l } else { r };
                if !self.sunk[shift.index()] {
                    let ValueDef::Result(band, 0) = self.f.values[a.index()].def else { unreachable!("a mask is computed") };
                    let (x, size, imm) = mask_of(self.f, band).expect("a mask was found to fit");
                    let a = self.use_val(x);
                    self.push(MInst::TestImm { size, a, imm });
                    return int_cc(cc);
                }
                if let Some(InstData::Binary { args: [k, s], .. }) = self.def(shift).cloned() {
                    let base = self.use_val(k);
                    let bit = self.use_val(s);
                    self.push(MInst::Bt { size, base, bit });
                    return if cc == IntCC::Ne { CC::B } else { CC::AE };
                }
            }
        }
        if self.imm(b, size) == Some(0) {
            let r = self.use_val(a);
            self.push(MInst::Test { size, a: r, b: r });
            int_cc(cc)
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
                Some(InstData::Binary { op: BinaryOp::Band, args }) => {
                    let ValueDef::Result(band, 0) = self.f.values[cond.index()].def else { unreachable!("it is computed") };
                    if let Some((x, size, imm)) = mask_of(self.f, band) {
                        let a = self.use_val(x);
                        self.push(MInst::TestImm { size, a, imm });
                    } else {
                        let (a, b) = (self.use_val(args[0]), self.use_val(args[1]));
                        self.push(MInst::Test { size: Size::S32, a, b });
                    }
                    return CC::NE;
                }
                _ => {}
            }
        }
        let r = self.use_val(cond);
        self.push(MInst::Test {
            size: Size::S32,
            a: r,
            b: r,
        });
        CC::NE
    }

    fn amode(&mut self, addr: Value, offset: i32) -> Amode {
        let (mut at, mut index, mut disp) = (addr, None, offset);
        while self.sunk[at.index()] {
            let Some(&InstData::Binary { op: BinaryOp::Iadd, args }) = self.def(at) else { break };
            if let Some((x, n)) = plus_constant(self.f, args) {
                disp += n;
                at = x;
            } else {
                let (base, by) = self.base_and_index(args);
                index = Some(by);
                at = base;
            }
        }
        Amode {
            base: self.use_val(at),
            index: index.map(|i| i.0),
            scale: index.map_or(0, |i| i.1),
            disp,
        }
    }

    /// `args` added, as a base and the register and shift of an index.
    fn base_and_index(&mut self, args: [Value; 2]) -> (Value, (VReg, u8)) {
        let (base, index, scaled) = scaled_index(self.f, args);
        match scaled.filter(|_| self.sunk[index.index()]) {
            Some((of, by)) => (base, (self.use_val(of), by)),
            None => (base, (self.use_val(index), 0)),
        }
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
        let (locs, size) = arg_locs(self.abi, &sig.params);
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
        self.push(MInst::Call(Box::new(CallInfo {
            target,
            reg_args,
            stack_args,
            rets,
            clobbers: self.abi.call_clobbers,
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
                let word = f.resolve(*value);
                if let Some((n, nan)) = crate::opt::usual_nan(f, word).filter(|_| self.sunk[word.index()]) {
                    let src = self.use_val(n);
                    let addr = self.amode(*addr, *offset);
                    self.push(MInst::StoreUsualNan { src, addr, nan });
                    return Ok(());
                }
                let src = self.use_val(*value);
                let addr = self.amode(*addr, *offset);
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
            InstData::Brif { cond, then, else_ } => {
                if !then.args.is_empty() || !else_.args.is_empty() {
                    return Err("x64: brif with arguments (critical edges not split)".into());
                }
                let (taken, not_taken) = (self.bmap[then.block.index()], self.bmap[else_.block.index()]);
                let mut cond = *cond;
                if let Some(Chain { all, mut tests }) = self.chains.remove(&cond) {
                    cond = tests.pop().expect("a chain has conditions");
                    for x in tests {
                        let cc = self.cond(x);
                        self.push(if all {
                            MInst::JccTo { cc: cc.invert(), target: not_taken }
                        } else {
                            MInst::JccTo { cc, target: taken }
                        });
                    }
                }
                let cc = self.cond(cond);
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
                let (x, index, disp) = match disp {
                    Some(d) => (x, None, d),
                    None if ty == Type::I64 => {
                        let (x, index) = self.base_and_index([x, y]);
                        (x, Some(index), 0)
                    }
                    None => (x, Some((self.use_val(y), 0)), 0),
                };
                let base = self.use_val(x);
                self.push(MInst::Lea {
                    size,
                    dst,
                    addr: Amode {
                        base,
                        index: index.map(|i| i.0),
                        scale: index.map_or(0, |i| i.1),
                        disp,
                    },
                });
                return Ok(());
            }
        }
        match op {
            Band if [a, b].iter().any(|&v| matches!(self.iconst(v), Some(0xff | 0xffff))) && !(self.iconst(a).is_some() && self.iconst(b).is_some()) => {
                let (x, mask) = if self.iconst(b).is_some() { (a, b) } else { (b, a) };
                let from = if self.iconst(mask) == Some(0xff) { 8 } else { 16 };
                let src = self.use_val(x);
                self.push(MInst::MovX { ext: Ext::Z { from }, dst, src });
            }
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
            ConvOp::Sext if self.sunk[arg.index()] => {
                let Some(&InstData::Load { addr, offset, .. }) = self.def(arg) else {
                    return Err("x64: an extended load without one".into());
                };
                let addr = self.amode(addr, offset);
                let kind = LoadKind::Ext(Ext::S { from: 32, to: Size::S64 });
                self.push(MInst::Load { kind, dst, addr });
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
            ConvOp::ToSint | ConvOp::ToSintAny => {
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
            | ConvOp::ToJsInt32
            | ConvOp::ToSintSat
            | ConvOp::ToUintSat => return Err(format!("x64: {op:?} reached lowering")),
        }
        Ok(())
    }
}
