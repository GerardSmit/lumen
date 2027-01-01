//! Functions that often return at once.
//!
//! A function with calls keeps what it needs across them in registers that it first saves for its caller. Where
//! it soon finds out that there is nothing to do, that is most of its work. [`part`] finds the block that
//! everything with a call is behind, the gate. The registers are saved there, and what comes before it returns
//! without having touched them. What both sides read gets a second value at the gate, which can be in another
//! register.

use crate::cfg::{native_layout, Cfg, Schedule};
use crate::ir::*;

/// Steps up to look for a gate that nothing leads around.
const MOST_STEPS: usize = 64;

/// Fewer returns than this before the gate, by how often the function runs, are not worth a second value.
const LEAST: f64 = 1.0 / 16.0;

pub(crate) struct Part {
    pub gate: Block,
    /// By block: whether it comes before the gate, or is it.
    pub before: Vec<bool>,
}

/// Keep the graph and schedule for lowering unless we actually split a block.
pub(crate) fn prepare(f: &mut Function, enabled: bool) -> (Cfg, Option<Schedule>, Option<Part>) {
    let cfg = Cfg::new(f);
    if !enabled {
        return (cfg, None, None);
    }
    let schedule = native_layout(f, &cfg).schedule(f, &cfg);
    let Some(part) = part(f, &cfg, &schedule) else {
        return (cfg, Some(schedule), None);
    };
    drop((cfg, schedule));
    (Cfg::new(f), None, Some(part))
}

/// The gate of `f`, if it has one that pays, and what is behind it made independent of what is before it.
/// Returning `None` must leave the function untouched.
fn part(f: &mut Function, cfg: &Cfg, schedule: &Schedule) -> Option<Part> {
    let returns = |b: &Block| f.terminator(*b).is_some_and(|t| matches!(f.inst(t), InstData::Return { .. }));
    if f.layout.iter().filter(|b| returns(b)).count() < 2 || f.values.iter().any(|v| v.ty == Type::V128) {
        return None;
    }
    let entry = f.entry();
    if !cfg.preds[entry.index()].is_empty() {
        return None;
    }
    let rare = &schedule.rare;
    let calls = |b: Block| f.blocks[b.index()].insts.iter().any(|&i| matches!(f.inst(i), InstData::Call { .. } | InstData::CallIndirect { .. }));
    let mut gate = cfg.rpo.iter().copied().filter(|&b| !rare[b.index()] && calls(b)).reduce(|a, b| cfg.common_dominator(a, b))?;
    // Nothing behind the gate leads back to it, or around it.
    let mut steps = 0..MOST_STEPS;
    while cfg.rpo.iter().any(|&b| cfg.dominates(gate, b) && f.successors(b).any(|s| s == gate || !cfg.dominates(gate, s))) {
        steps.next()?;
        gate = cfg.idom[gate.index()].filter(|&up| up != gate)?;
    }
    if gate == entry {
        return None;
    }
    let behind: Vec<bool> = (0..f.blocks.len()).map(|b| cfg.is_reachable(Block(b as u32)) && cfg.dominates(gate, Block(b as u32))).collect();
    let often = &schedule.often;
    let early = || cfg.rpo.iter().filter(|b| !behind[b.index()]);
    if early().any(|b| often[b.index()] > 1.0) || early().filter(|b| returns(b)).map(|b| often[b.index()]).sum::<f64>() < LEAST {
        return None;
    }

    let at = f.layout.iter().position(|&b| b == gate)?;

    // Who reads each value.
    let (mut before, mut after) = (vec![0u32; f.values.len()], vec![false; f.values.len()]);
    let mut made = vec![false; f.values.len()];
    for &b in &cfg.rpo {
        let behind = behind[b.index()];
        for &i in &f.blocks[b.index()].insts {
            f.inst(i).for_each_arg(|v| match behind {
                true => after[v.index()] = true,
                false => before[v.index()] += 1,
            });
            if behind {
                f.results(i).iter().for_each(|r| made[r.index()] = true);
            }
        }
        if behind && b != gate {
            f.blocks[b.index()].params.iter().for_each(|p| made[p.index()] = true);
        }
    }
    // What only the blocks behind the gate read is made there.
    let mut moved: Vec<Inst> = Vec::new();
    for &b in cfg.rpo.iter().rev().filter(|b| !behind[b.index()]) {
        let mut stay: Vec<Inst> = f.blocks[b.index()].insts.iter().copied().collect();
        for k in (0..stay.len()).rev() {
            let i = stay[k];
            let flags = f.mem_flags(i);
            let free = f.inst(i).is_pure() || matches!(f.inst(i), InstData::Load { .. }) && flags.readonly && flags.notrap;
            let &[r] = f.results(i) else { continue };
            if !free || before[r.index()] != 0 || !after[r.index()] {
                continue;
            }
            f.inst(i).for_each_arg(|v| {
                before[v.index()] -= 1;
                after[v.index()] = true;
            });
            made[r.index()] = true;
            moved.push(stay.remove(k));
        }
        f.blocks[b.index()].insts = stay.into_iter().collect();
    }

    let body = f.create_block();
    let mut start: Vec<Inst> = Vec::new();
    let mut args = ValueList::new();
    let mut new: Vec<Value> = (0..f.values.len() as u32).map(Value).collect();
    for v in (0..new.len()).filter(|&v| after[v] && !made[v]) {
        let old = Value(v as u32);
        let constant = f.def_of(old).filter(|d| matches!(d, InstData::Iconst { .. } | InstData::F32const { .. } | InstData::F64const { .. })).cloned();
        new[v] = if let Some(data) = constant {
            let i = f.make_inst(data);
            start.push(i);
            f.results(i)[0]
        } else {
            args.push(old);
            f.append_block_param(body, f.value_type(old))
        };
    }
    start.extend(moved.into_iter().rev());
    start.extend(f.blocks[gate.index()].insts.iter().copied());
    f.blocks[body.index()].insts = start.into_iter().collect();
    for b in (0..behind.len()).filter(|&b| behind[b] && b != gate.index()).chain([body.index()]) {
        for k in 0..f.blocks[b].insts.len() {
            let i = f.blocks[b].insts[k];
            f.insts[i.index()].map_args(|v| new.get(v.index()).copied().unwrap_or(v));
        }
    }
    let jump = f.make_inst(InstData::Jump { dest: BlockCall { block: body, args } });
    f.blocks[gate.index()].insts = std::iter::once(jump).collect();
    f.layout.insert(at + 1, body);
    let mut before: Vec<bool> = (0..f.blocks.len()).map(|b| behind.get(b) == Some(&false)).collect();
    before[gate.index()] = true;
    Some(Part { gate, before })
}
