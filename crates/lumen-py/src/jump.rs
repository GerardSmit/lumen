//! Assigning `frame.f_lineno` from a trace function: moves the running frame to the first
//! instruction of another line, after checking that the stack and the block stack there are
//! compatible with the ones here. The check follows the VM's own instructions with an abstract
//! stack (what kind of item sits in each slot), starting from the first instruction.

use crate::bytecode::Code;
use crate::object::*;
use crate::vm::Interp;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Slot {
    Value,
    Iter,
    PrevExc,
    Exc,
    Exit,
}

#[derive(Clone, PartialEq, Debug)]
struct State {
    stack: Vec<Slot>,
    blocks: Vec<(u32, u32)>,
    /// For code written from Lumen IR: the IR register of each stack slot, and its frame register
    /// when it has one place.
    regs: Vec<u32>,
    places: Vec<Option<u32>>,
}

/// What the blocks of code written from Lumen IR keep at the instructions lines start on: the
/// registers [`Slot`]s live in, and the handlers (instruction, register of the exception).
#[derive(Clone, Debug)]
pub(crate) struct IrBlocks {
    at: Vec<u32>,
    states: Vec<State>,
}

impl Slot {
    const ALL: [Slot; 5] = [Slot::Value, Slot::Iter, Slot::PrevExc, Slot::Exc, Slot::Exit];
}

impl IrBlocks {
    pub(crate) fn encode(&self, w: &mut lumen_common::aot::wire::Writer) {
        w.usize(self.at.len());
        self.at.iter().for_each(|&a| w.uv(u64::from(a)));
        w.usize(self.states.len());
        for s in &self.states {
            w.usize(s.stack.len());
            s.stack.iter().for_each(|&k| w.u8(Slot::ALL.iter().position(|&a| a == k).unwrap_or(0) as u8));
            w.usize(s.blocks.len());
            s.blocks.iter().for_each(|&(a, b)| {
                w.uv(u64::from(a));
                w.uv(u64::from(b));
            });
            w.usize(s.regs.len());
            s.regs.iter().for_each(|&r| w.uv(u64::from(r)));
            w.usize(s.places.len());
            for p in &s.places {
                w.bool(p.is_some());
                if let Some(p) = p {
                    w.uv(u64::from(*p));
                }
            }
        }
    }

    pub(crate) fn decode(r: &mut lumen_common::aot::wire::Reader<'_>) -> Result<Self, String> {
        let at = (0..r.count()?).map(|_| r.u32()).collect::<Result<Vec<_>, _>>()?;
        let mut states = Vec::new();
        for _ in 0..r.count()? {
            let stack = (0..r.count()?)
                .map(|_| Slot::ALL.get(r.u8()? as usize).copied().ok_or_else(|| String::from("bad stack slot")))
                .collect::<Result<Vec<_>, _>>()?;
            let blocks = (0..r.count()?).map(|_| Ok((r.u32()?, r.u32()?))).collect::<Result<Vec<_>, String>>()?;
            let regs = (0..r.count()?).map(|_| r.u32()).collect::<Result<Vec<_>, _>>()?;
            let places = (0..r.count()?)
                .map(|_| Ok(if r.bool()? { Some(r.u32()?) } else { None }))
                .collect::<Result<Vec<_>, String>>()?;
            states.push(State { stack, blocks, regs, places });
        }
        if at.len() != states.len() {
            return Err("block states differ from their positions".into());
        }
        Ok(IrBlocks { at, states })
    }

    /// The state at the line start at or before instruction `at`.
    fn at(&self, at: usize) -> Option<&State> {
        let k = self.at.partition_point(|&a| a as usize <= at).checked_sub(1)?;
        self.states.get(k)
    }
}

/// The blocks of IR function `f` at its line starts. `held` are the registers its blocks keep,
/// outer first; `registers` gives the frame register of each. None when nothing is held.
pub(crate) fn ir_blocks(
    f: &lumen_vm::ir::Function,
    held: &[(Slot, lumen_vm::ir::Reg)],
    line_starts: &[bool],
    registers: &[Option<u16>],
) -> Option<IrBlocks> {
    use lumen_vm::ir::{successors, Flow};
    let has_handlers = f.code.iter().any(|i| matches!(i.op, lumen_vm::ir::Op::Enter { .. }));
    if held.is_empty() && !has_handlers {
        return None;
    }
    let held: Vec<(Slot, lumen_vm::ir::Reg, Option<u32>)> = held.iter().map(|&(s, r)| (s, r, registers.get(r).copied().flatten().map(u32::from))).take(64).collect();
    let flow = Flow::of(f).ok()?;
    let n = f.code.len();
    let mut state = vec![None; n];
    // Where an error at each instruction goes: the innermost handler, which receives it in its register.
    let mut exits: Vec<Vec<(usize, lumen_vm::ir::Reg)>> = vec![Vec::new(); n];
    for &((s, at), _) in &flow.nodes {
        state[at].get_or_insert(s);
        if let Some(h) = flow.handlers(s).last() {
            if !exits[at].contains(&(h.at, h.value)) {
                exits[at].push((h.at, h.value));
            }
        }
    }
    let bit = |r: lumen_vm::ir::Reg| held.iter().position(|h| h.1 == r).map(|k| 1u64 << k);
    let (mut uses, mut defs) = (vec![0u64; n], vec![0u64; n]);
    for (at, i) in f.code.iter().enumerate() {
        i.op.visit(&mut |r, written| {
            if let Some(b) = bit(r) {
                if written { defs[at] |= b } else { uses[at] |= b }
            }
        });
    }
    let mut live = vec![0u64; n + 1];
    loop {
        let mut changed = false;
        for at in (0..n).rev() {
            let op = &f.code[at].op;
            let mut out = successors(at, op).fold(0, |o, s| o | live.get(s).copied().unwrap_or(0));
            for &(h, value) in &exits[at] {
                out |= live[h] & !bit(value).unwrap_or(0);
            }
            let new = uses[at] | (out & !defs[at]);
            if new != live[at] {
                live[at] = new;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let (mut at, mut states) = (Vec::new(), Vec::new());
    for i in (0..n).filter(|&i| line_starts.get(i).copied().unwrap_or(false)) {
        let Some(s) = state[i] else { continue };
        let kept: Vec<&(Slot, lumen_vm::ir::Reg, Option<u32>)> = held.iter().enumerate().filter(|(k, _)| live[i] & (1 << k) != 0).map(|(_, h)| h).collect();
        let blocks = flow
            .handlers(s)
            .iter()
            .filter_map(|h| Some((h.at as u32, u32::from(registers.get(h.value).copied().flatten()?))))
            .collect();
        at.push(i as u32);
        states.push(State {
            stack: kept.iter().map(|h| h.0).collect(),
            blocks,
            regs: kept.iter().map(|h| h.1 as u32).collect(),
            places: kept.iter().map(|h| h.2).collect(),
        });
    }
    if lumen_vm::ir::logging() {
        eprintln!("[ir] blocks of {}: held {held:?}", f.name);
        for (a, s) in at.iter().zip(&states) {
            eprintln!("  {a}: {s:?}");
        }
    }
    Some(IrBlocks { at, states })
}

/// Checks that `target` can replace `source` as the next instruction and returns the number of
/// stack items to keep.
fn check_move(source: &State, target: &State) -> Result<usize, &'static str> {
    let same = |i: usize| source.stack[i] == target.stack[i] && source.regs.get(i) == target.regs.get(i);
    let common = (0..source.stack.len().min(target.stack.len())).take_while(|&i| same(i)).count();
    if common < target.stack.len() {
        return Err(match target.stack[common] {
            Slot::Iter if common == source.stack.len() => "can't jump into the body of a for loop",
            Slot::Exc | Slot::PrevExc if common == source.stack.len() => "can't jump into an 'except' block as there's no exception",
            _ if common == source.stack.len() => "can't jump into the middle of a block: incompatible stack",
            _ => "can't jump: the stack at the target line does not match the stack here",
        });
    }
    Ok(common)
}

/// The first op of `line` and the stack states before op `pc - 1` (the source) and there, with
/// the number of stack items the move keeps; errors as CPython words them.
fn resolve(it: &mut Interp, code: &Code, pc: usize, line: i64) -> R<(usize, State, State, usize)> {
    let first = code.lines().iter().copied().filter(|&l| l != 0).min().map_or(code.first_line, |m| m.min(code.first_line));
    let last = code.lines().iter().copied().max().unwrap_or(code.first_line);
    if line < first as i64 {
        return Err(it.value_error(&format!("line {line} comes before the current code block")));
    }
    if line > last as i64 {
        return Err(it.value_error(&format!("line {line} comes after the current code block")));
    }
    let Some(target) = lumen_common::lineno::first_instruction_at_or_after(code.lines(), line as u32) else {
        return Err(it.value_error(&format!("line {line} comes after the current code block")));
    };
    // The code keeps no operand stack: what its blocks hold is in registers.
    let none = State { stack: Vec::new(), blocks: Vec::new(), regs: Vec::new(), places: Vec::new() };
    let Some(blocks) = code.info().blocks.as_ref() else { return Ok((target, none.clone(), none, 0)) };
    let (source, dest) = (blocks.at(pc.wrapping_sub(1)).unwrap_or(&none), blocks.at(target).unwrap_or(&none));
    match check_move(source, dest) {
        Ok(keep) => Ok((target, source.clone(), dest.clone(), keep)),
        Err(msg) => Err(it.value_error(msg)),
    }
}

/// A checked `f_lineno` move for a frame whose stack lives elsewhere (the shared loop).
pub struct Plan {
    /// The legacy op to continue at.
    pub target: usize,
    /// The stack and the block stack stay as they are.
    pub in_place: bool,
    /// The stack slots the move drops, innermost last: (depth, or frame register for code written
    /// from Lumen IR, and whether it holds the exception that was being handled before an
    /// `except` block, to restore).
    pub drop: Vec<(usize, bool)>,
    /// The blocks both positions share (outermost first); the target's other blocks follow
    /// as (legacy handler pc, stack depth).
    pub keep_blocks: usize,
    pub push_blocks: Vec<(usize, usize)>,
}

/// The checks of an `f_lineno` move for a frame at legacy `pc` (the op after the current one).
pub fn plan(it: &mut Interp, code: &Code, pc: usize, line: i64) -> R<Plan> {
    let (target, source, dest, keep) = resolve(it, code, pc, line)?;
    let in_place = keep == source.stack.len() && keep == dest.stack.len() && source.blocks == dest.blocks;
    // Code written from Lumen IR drops what has a register of its own; the rest stays behind.
    let drop = (keep..source.stack.len())
        .filter_map(|d| {
            let at = if source.regs.is_empty() { d } else { (*source.places.get(d)?)? as usize };
            Some((at, source.stack[d] == Slot::PrevExc))
        })
        .collect();
    let keep_blocks = source.blocks.iter().zip(&dest.blocks).take_while(|(a, b)| a == b).count();
    let push_blocks = dest.blocks[keep_blocks..].iter().map(|&(h, d)| (h as usize, d as usize)).collect();
    Ok(Plan { target, in_place, drop, keep_blocks, push_blocks })
}
