//! How long loops go on, as far as their tests against a limit tell while they run.

use std::cmp::Reverse;

use super::translate::written;
use super::{ArithOp, Insn, Lang, Op, Proto};

/// A frame of `p` at the end of a turn of a loop.
pub(super) struct At<'a, L: Lang> {
    pub p: &'a Proto<L>,
    pub regs: &'a [L::Value],
    pub upvals: &'a [L::Value],
}

/// The words that the loops around `header`, to which `at` jumps back, run from here on. A loop whose
/// test does not tell counts for the turn it is in.
pub(super) fn words_left<L: Lang>(lang: &mut L, at: &At<L>, header: usize) -> f64 {
    let p = at.p;
    let code: Vec<(usize, Insn)> = p.insns().collect();
    let mut loops: Vec<(usize, usize)> = Vec::new();
    for &(pc, ref i) in code.iter().filter(|(pc, _)| *pc >= header) {
        let Some(to) = i.target(pc).filter(|&to| to <= header) else { continue };
        match loops.iter_mut().find(|l| l.0 == to) {
            Some(l) => l.1 = pc,
            None => loops.push((to, pc)),
        }
    }
    loops.sort_by_key(|l| Reverse(l.0));
    // What the loop inside takes each time, and its words.
    let (mut left, mut inner, mut inside) = (0.0, 0.0, 0);
    for (head, back) in loops {
        let size = back + 1 - head;
        let turn = size.saturating_sub(inside) as f64 + inner;
        let (rest, all) = turns(lang, &code, at, (head, back)).unwrap_or((0.0, 1.0));
        left += rest * turn;
        (inner, inside) = (all * turn, size);
    }
    left
}

/// The turns that the loop from `head` to `back` has left, and about how many it has in all: it goes
/// through a sequence, or steps a number by a constant towards a limit that stays after the test.
fn turns<L: Lang>(lang: &mut L, code: &[(usize, Insn)], frame: &At<L>, (head, back): (usize, usize)) -> Option<(f64, f64)> {
    let body = &code[code.partition_point(|&(pc, _)| pc < head)..];
    let body = &body[..body.partition_point(|&(pc, _)| pc <= back)];
    let regs = frame.regs;
    if let Some((_, i)) = body.first().filter(|(_, i)| i.op() == Some(Op::IterNext)) {
        let (at, all) = (L::num(regs.get(i.b() + 1)?)?, lang.length(regs.get(i.b())?)? as f64);
        return Some(((all - at).max(0.0), all));
    }
    let at = body.iter().position(|(pc, i)| i.target(*pc).is_some())?;
    let (pc, test) = &body[at];
    if !matches!(test.op()?, Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe) || test.target(*pc)? <= back {
        return None;
    }
    let writes = |i: &Insn, r: usize| written::<L>(i).into_iter().flatten().any(|(first, n)| r >= first && r - first < n);
    // What a turn adds to a register, which nothing else is known to write after the test. (One that is
    // read anew before each test holds a limit.)
    let step = |r: usize| -> Option<f64> {
        if body[..at].iter().any(|(_, i)| writes(i, r)) {
            return Some(0.0);
        }
        let mut by = None;
        for (_, i) in &body[at..] {
            if !writes(i, r) {
                continue;
            }
            let k = || frame.p.consts.get(i.c()).and_then(L::num);
            let step = match i.op()? {
                Op::AddK if i.b() == r => k()?,
                Op::SubK if i.b() == r => -k()?,
                _ => return None,
            };
            if by.replace(step).is_some() {
                return None;
            }
        }
        Some(by.unwrap_or(0.0))
    };
    let (a, b) = (test.a(), (test.aux & 0xff) as usize);
    let (dx, dy) = (step(a)?, step(b)?);
    let (x, y) = compared(lang, frame, &body[..at], (a, b))?;
    let (now, limit, by) = if dx != 0.0 && dy == 0.0 { (x, y, dx) } else if dy != 0.0 && dx == 0.0 { (y, x, dy) } else { return None };
    let rest = (limit - now) / by;
    (rest > 0.0).then_some((rest, rest.max(limit / by)))
}

/// The numbers in the registers `a` and `b` after `code`, if finding out runs nothing.
fn compared<L: Lang>(lang: &mut L, frame: &At<L>, code: &[(usize, Insn)], (a, b): (usize, usize)) -> Option<(f64, f64)> {
    let mut new: Vec<(usize, L::Value)> = Vec::new();
    let find = |new: &[(usize, L::Value)], r: usize| -> Option<L::Value> {
        new.iter().rev().find(|n| n.0 == r).map(|n| &n.1).or_else(|| frame.regs.get(r)).cloned()
    };
    for (_, i) in code {
        let op = i.op()?;
        let constant = |k: usize| frame.p.consts.get(k).cloned();
        let number = |r: usize| L::num(&find(&new, r)?);
        let value = match op {
            Op::Nop => continue,
            Op::Move => find(&new, i.b())?,
            Op::LoadK => constant(i.du())?,
            Op::LoadKX => constant(i.aux as usize)?,
            Op::LoadInt => L::from_num(i.d() as f64),
            Op::GetUpval => frame.upvals.get(i.b())?.clone(),
            Op::GetUpvalCell => L::cell_get(frame.upvals.get(i.b())?),
            Op::GetCell => L::cell_get(&find(&new, i.b())?),
            Op::GetField => lang.get_field_fast(&find(&new, i.b())?, &constant(i.k())?, frame.p.ic(i.ic()))?,
            _ => {
                let kind = ArithOp::of(op)?;
                let y = if op.arithmetic_constant() { L::num(&constant(i.c())?)? } else { number(i.c())? };
                L::from_num(L::arith_num(kind, number(i.b())?, y)?)
            }
        };
        new.push((i.a(), value));
    }
    Some((L::num(&find(&new, a)?)?, L::num(&find(&new, b)?)?))
}
