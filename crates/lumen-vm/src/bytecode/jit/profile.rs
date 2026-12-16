//! Branch history is a layout hint, never a proof. Two saturating nibbles
//! share the per-word feedback byte with result kinds. Conditional jumps do
//! not produce results. As for reads, the index is the *last* word, including
//! any auxiliary word. A single observation against the trend cancels a
//! cold hint even if the other counter has already saturated.

use super::ProtoJit;
use crate::bytecode::{Insn, Op};

impl ProtoJit {
    #[inline(always)]
    pub(in crate::bytecode) fn note_branch(&self, last: usize, taken: bool) {
        if let Some(cell) = self.feedback_cell(last) {
            let old = cell.get();
            let shift = (taken as u8) << 2;
            if old >> shift & 15 != 15 {
                cell.set(old + (1 << shift));
            }
        }
    }

    /// The unobserved successor after at least fifteen identical outcomes.
    /// No other opcodes interpret their feedback as a branch count.
    fn rare_edge(&self, pc: usize, insn: Insn) -> Option<usize> {
        let next = pc + insn.len as usize;
        let counts = self.feedback(next - 1);
        if !matches!(counts, 0x0f | 0xf0)
            || !matches!(
                insn.op(),
                Some(
                    Op::JumpIf
                        | Op::JumpIfNot
                        | Op::JumpIfEq
                        | Op::JumpIfNe
                        | Op::JumpIfLt
                        | Op::JumpIfLe
                        | Op::JumpIfGt
                        | Op::JumpIfGe
                )
            )
        {
            return None;
        }
        let target = insn.target(pc)?;
        (next != target).then_some(if counts == 0xf0 { next } else { target })
    }
}

/// Tag only exclusive successors. A join, a loop entry or a block with no
/// samples keeps the static layout. The backend propagates the tag to blocks
/// dominated by that successor.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Incoming {
    #[default]
    None,
    Rare,
    Normal,
}

impl Incoming {
    pub(super) fn observe(
        dest: &mut [Self],
        jit: &ProtoJit,
        pc: usize,
        insn: Insn,
        at: &[u32],
        succ: &[usize],
    ) {
        let rare = if succ.len() == 2 {
            jit.rare_edge(pc, insn)
        } else {
            None
        };
        for &s in succ {
            let entry = &mut dest[at[s] as usize];
            *entry = if *entry == Self::None && rare == Some(s) {
                Self::Rare
            } else {
                Self::Normal
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::insn::ad;

    fn branch(op: Op, len: u8, d: i16) -> Insn {
        Insn {
            word: ad(op as u8, 0, d),
            aux: 0,
            aux2: 0,
            len,
        }
    }

    #[test]
    fn translating_without_samples_keeps_the_table_unallocated() {
        let jit = ProtoJit::new(1024);
        let cmp = branch(Op::JumpIfLt, 2, 1);
        assert_eq!(jit.feedback(1), 0);
        assert_eq!(jit.rare_edge(0, cmp), None);
        assert!(jit.fb.get().is_none());
        jit.note_branch(1, true);
        let cells = jit.fb.get().unwrap();
        assert_eq!(cells.len(), 1024);
        assert_eq!(jit.feedback(1), 16);
        jit.note_branch(2, false);
        assert_eq!(cells[2].get(), 1);
    }

    #[test]
    fn counts_are_independent_saturating_and_use_the_last_word() {
        let cmp = branch(Op::JumpIfLt, 2, 1);
        for taken in [true, false] {
            let jit = ProtoJit::new(4);
            for _ in 0..15 {
                assert_eq!(jit.rare_edge(0, cmp), None);
                jit.note_branch(1, taken);
            }
            for _ in 0..300 {
                jit.note_branch(1, taken);
            }
            assert_eq!(jit.rare_edge(0, cmp), Some(if taken { 2 } else { 3 }));
            assert_eq!(jit.rare_edge(0, branch(Op::JumpIfNot, 1, 1)), None);
            assert_eq!(jit.rare_edge(0, branch(Op::JumpIfGe, 2, 0)), None);
            jit.note_branch(1, !taken);
            assert_eq!(jit.rare_edge(0, cmp), None);
            for _ in 0..300 {
                jit.note_branch(1, !taken);
            }
            assert_eq!(jit.feedback(1), 255);
        }
    }

    #[test]
    fn a_join_is_never_cold_from_just_one_predecessor() {
        let jit = ProtoJit::new(4);
        for _ in 0..15 {
            jit.note_branch(0, false);
        }
        let at = [0, 1, 2, 3];
        let mut dest = [Incoming::None; 4];
        Incoming::observe(
            &mut dest,
            &jit,
            0,
            branch(Op::JumpIfNot, 1, 2),
            &at,
            &[1, 3],
        );
        assert!(dest[1] == Incoming::Normal && dest[3] == Incoming::Rare);
        Incoming::observe(&mut dest, &jit, 2, branch(Op::Jump, 1, 0), &at, &[3]);
        assert!(dest[3] == Incoming::Normal);
        Incoming::observe(
            &mut dest,
            &jit,
            0,
            branch(Op::JumpIfNot, 1, 2),
            &at,
            &[1, 3],
        );
        assert!(dest[3] == Incoming::Normal);
    }
}
