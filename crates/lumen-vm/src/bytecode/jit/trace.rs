//! OSR traces. Keep only the instructions on supported paths from the hot
//! header back to itself. An edge to anything else is a precise side exit.
//! The whole prototype still participates in liveness analysis, so each exit
//! writes back exactly what its interpreter continuation can observe.

use super::{analyze, flags, leaf_op, Lang, Proto};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Skip,
    Emit,
    Exit,
}

pub(super) struct Region {
    pub header: usize,
    pub back: usize,
    pub actions: Vec<Action>,
}

impl Region {
    pub fn select<L: Lang>(p: &Proto<L>, header: usize, exits: &[u32]) -> Option<Self> {
        let back = p.insns()
            .filter(|(pc, i)| i.op().is_some_and(|op| op.has(flags::BACK)) && i.target(*pc) == Some(header))
            .map(|(pc, _)| pc)
            .last()?;
        if back < header || exits.iter().any(|&pc| (header..=back).contains(&(pc as usize))) {
            return None;
        }
        // Walk from the header, stopping before a call or interpreter-only
        // instruction. Record predecessors only for eligible operations.
        let mut pred = vec![Vec::new(); back - header + 1];
        let mut actions = vec![Action::Skip; p.code.len()];
        let mut work = vec![header];
        while let Some(pc) = work.pop() {
            if !(header..=back).contains(&pc) || actions[pc] != Action::Skip {
                continue;
            }
            actions[pc] = Action::Exit;
            let i = p.insn(pc)?;
            if !leaf_op::<L>(&i) {
                continue;
            }
            let (succ, ends) = analyze::flow(p, pc, &i);
            if ends {
                continue;
            }
            for s in succ {
                if (header..=back).contains(&s) {
                    pred[s - header].push(pc);
                    work.push(s);
                }
            }
        }
        // No complete native iteration would mean a transition on every turn.
        if pred[0].is_empty() {
            return None;
        }
        actions.fill(Action::Skip);
        work.push(header);
        while let Some(pc) = work.pop() {
            if actions[pc] == Action::Emit {
                continue;
            }
            actions[pc] = Action::Emit;
            work.extend_from_slice(&pred[pc - header]);
            // Branch targets outside the cycle get a small exit stub, even
            // when the target precedes the header in bytecode order.
            for s in analyze::flow(p, pc, &p.insn(pc)?).0 {
                let action = actions.get_mut(s)?;
                if *action == Action::Skip {
                    *action = Action::Exit;
                }
            }
        }
        Some(Self { header, back, actions })
    }
}
